//! The graphs under `/usage`: the context of each model call in this
//! session, and the tokens per day and per model over the last two weeks,
//! read from the usage log, and from the sessions saved in every project for
//! the time before the log began.
//!
//! Each part has a fill pattern of its own besides its colour, so the
//! graphs read the same without colours.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::{Duration, SystemTime};

use chrono::{Days, Local, NaiveDate, TimeZone};
use runtime::TokenUsage;
use serde_json::Value;

use crate::cost::Price;
use crate::render::{current_theme, output_cols, ThemeName};
use crate::usage_log::{self, Call};

const DAYS: u64 = 14;
const MODELS: usize = 6;
/// Rows of the call graph.
const HEIGHT: u64 = 8;
const DEFAULT_WIDTH: usize = 80;
const MAX_WIDTH: usize = 100;

/// What a stretch of a bar stands for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Cached,
    Input,
    Output,
}

impl Part {
    const fn glyph(self) -> char {
        match self {
            Self::Cached => '░',
            Self::Input => '█',
            Self::Output => '▒',
        }
    }

    /// `count` cells of this part.
    fn fill(self, count: usize, color: bool) -> String {
        let cells = self.glyph().to_string().repeat(count);
        if !color || count == 0 {
            return cells;
        }
        let light = matches!(
            current_theme(),
            ThemeName::Light | ThemeName::SolarizedLight
        );
        let [r, g, b] = match (self, light) {
            (Self::Cached, _) => [0x80, 0x80, 0x80],
            (Self::Input, false) => [0x33, 0x8c, 0xed],
            (Self::Input, true) => [0x25, 0x7d, 0xe0],
            (Self::Output, false) => [0xe7, 0x66, 0x24],
            (Self::Output, true) => [0xf4, 0x72, 0x30],
        };
        format!("\x1b[38;2;{r};{g};{b}m{cells}\x1b[39m")
    }

    fn legend(self, label: &str, color: bool) -> String {
        format!("{} {label}", self.fill(1, color))
    }
}

/// The graphs for a session whose model calls used `calls`.
pub(crate) fn report(calls: &[TokenUsage]) -> String {
    let color = output_cols().is_some() && current_theme() != ThemeName::None;
    let width = output_cols().unwrap_or(DEFAULT_WIDTH).min(MAX_WIDTH);
    let today = Local::now().date_naive();
    [
        call_graph(calls, width, color),
        history_graphs(&recent_calls(), Price::of, today, width, color),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n\n")
}

/// A column per model call: how much it read from the cache, and how much
/// was new. `None` before two calls, which show nothing a number does not.
fn call_graph(calls: &[TokenUsage], width: usize, color: bool) -> Option<String> {
    // "  1234k │" before the columns, and a margin after them.
    let room = width.saturating_sub(12).max(10);
    let shown = &calls[calls.len().saturating_sub(room)..];
    let sizes = shown
        .iter()
        .map(|call| {
            let cached = u64::from(call.cache_read_input_tokens);
            let new = u64::from(call.input_tokens) + u64::from(call.cache_creation_input_tokens);
            (cached, cached + new)
        })
        .collect::<Vec<_>>();
    let top = sizes.iter().map(|(_, total)| *total).max()?;
    if shown.len() < 2 || top == 0 {
        return None;
    }
    let gap = usize::from(shown.len() * 2 <= room);
    let mut lines = vec![format!(
        "Context read by each model call{}   {}  {}",
        if shown.len() < calls.len() {
            format!(" (last {} of {})", shown.len(), calls.len())
        } else {
            String::new()
        },
        Part::Cached.legend("cached", color),
        Part::Input.legend("new", color),
    )];
    for row in (1..=HEIGHT).rev() {
        let label = if row == HEIGHT {
            tokens(top)
        } else if row == HEIGHT / 2 {
            tokens(top / 2)
        } else {
            String::new()
        };
        let mut line = format!("  {label:>6} │");
        for (cached, total) in &sizes {
            let filled = cells(*total, top, HEIGHT);
            // In proportion, so a few new tokens on a long context do not
            // look like a cache miss.
            let new = rounded(total - cached, top, HEIGHT);
            let cached = if *cached == 0 {
                0
            } else {
                filled - new.min(filled)
            };
            line.push_str(&if row > filled {
                " ".to_string()
            } else if row > cached {
                Part::Input.fill(1, color)
            } else {
                Part::Cached.fill(1, color)
            });
            line.push_str(&" ".repeat(gap));
        }
        lines.push(line.trim_end().to_string());
    }
    let columns = shown.len() * (1 + gap) - gap;
    lines.push(format!("  {:>6} └{}", 0, "─".repeat(columns)));
    let first = (calls.len() - shown.len() + 1).to_string();
    let last = format!("call {}", calls.len());
    if columns > first.len() + last.len() {
        let space = columns - first.len() - last.len();
        lines.push(format!("{:10}{first}{}{last}", "", " ".repeat(space)));
    }
    Some(lines.join("\n"))
}

/// Rows or columns for `value` when `top` takes `size`; something is never
/// shown as nothing.
fn cells(value: u64, top: u64, size: u64) -> u64 {
    if value == 0 || top == 0 {
        return 0;
    }
    rounded(value, top, size).clamp(1, size)
}

const fn rounded(value: u64, top: u64, size: u64) -> u64 {
    (value * size + top / 2) / top
}

/// Tokens summed over many calls.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Tokens {
    /// Input not read from a cache.
    input: u64,
    output: u64,
    /// Dollars to pay, as far as the prices are known.
    dollars: f64,
}

impl Tokens {
    const fn total(self) -> u64 {
        self.input + self.output
    }

    fn add(&mut self, other: Self) {
        self.input += other.input;
        self.output += other.output;
        self.dollars += other.dollars;
    }

    fn of(usage: TokenUsage, price: Price) -> Self {
        Self {
            input: u64::from(usage.input_tokens) + u64::from(usage.cache_creation_input_tokens),
            output: u64::from(usage.output_tokens),
            dollars: price.dollars(usage).unwrap_or(0.0),
        }
    }
}

fn day_of(ms: i64) -> Option<NaiveDate> {
    Some(Local.timestamp_millis_opt(ms).single()?.date_naive())
}

fn history_graphs(
    calls: &[Call],
    price_of: impl Fn(&str) -> Price,
    today: NaiveDate,
    width: usize,
    color: bool,
) -> Option<String> {
    let mut days = (0..DAYS)
        .rev()
        .filter_map(|back| today.checked_sub_days(Days::new(back)))
        .map(|day| (day, Tokens::default()))
        .collect::<BTreeMap<_, _>>();
    let mut models = BTreeMap::<String, (Price, Tokens)>::new();
    for call in calls {
        if let Some(day) = day_of(call.at).and_then(|day| days.get_mut(&day)) {
            let (price, used) = models
                .entry(model_name(&call.model))
                .or_insert_with_key(|model| (price_of(model), Tokens::default()));
            let tokens = Tokens::of(call.usage, *price);
            day.add(tokens);
            used.add(tokens);
        }
    }
    let mut models = models
        .into_iter()
        .filter(|(_, (_, used))| used.total() > 0)
        .map(|(model, (price, used))| {
            let cost = match price {
                Price::Local => "local".to_string(),
                Price::Plan(_) => "Go plan".to_string(),
                Price::Tokens(_) => dollars(used.dollars),
                Price::Unknown => "price unknown".to_string(),
            };
            (model, used, cost)
        })
        .collect::<Vec<_>>();
    if models.is_empty() {
        return None;
    }
    models.sort_by_key(|(_, used, _)| std::cmp::Reverse(used.total()));
    if models.len() > MODELS {
        let mut rest = Tokens::default();
        let others = models.split_off(MODELS - 1);
        for (_, used, _) in &others {
            rest.add(*used);
        }
        let cost = paid(rest.dollars);
        models.push((format!("{} others", others.len()), rest, cost));
    }
    let days = days
        .into_iter()
        .map(|(day, used)| {
            let cost = paid(used.dollars);
            (day.format("%a %d %b").to_string(), used, cost)
        })
        .collect::<Vec<_>>();
    Some(format!(
        "Tokens per day, all projects (without cached input)   {}  {}\n{}\n\nTokens per model, the same {DAYS} days\n{}",
        Part::Input.legend("input", color),
        Part::Output.legend("output", color),
        bars(&days, width, color),
        bars(&models, width, color),
    ))
}

/// A horizontal bar per row, with its total and cost after it.
fn bars(rows: &[(String, Tokens, String)], width: usize, color: bool) -> String {
    let names = rows
        .iter()
        .map(|(name, _, _)| name.chars().count())
        .max()
        .unwrap_or(0)
        .min(width / 2);
    let top = rows
        .iter()
        .map(|(_, used, _)| used.total())
        .max()
        .unwrap_or(0);
    let notes = rows
        .iter()
        .map(|(_, _, cost)| cost.chars().count())
        .max()
        .unwrap_or(0);
    let room = width.saturating_sub(names + notes + 13).max(10) as u64;
    rows.iter()
        .map(|(name, used, cost)| {
            let length = cells(used.total(), top, room);
            let output = cells(used.output, top, room).min(length);
            let input = length - output;
            let name = if name.chars().count() > names {
                let kept = name.chars().take(names.saturating_sub(1));
                kept.chain(['…']).collect()
            } else {
                name.clone()
            };
            let bar = format!(
                "{}{}",
                Part::Input.fill(usize::try_from(input).unwrap_or(0), color),
                Part::Output.fill(usize::try_from(output).unwrap_or(0), color),
            );
            let total = match used.total() {
                0 => "·".to_string(),
                total if cost.is_empty() => format!(" {}", tokens(total)),
                total => format!(" {} · {cost}", tokens(total)),
            };
            format!("  {name:<names$} {bar}{total}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn dollars(amount: f64) -> String {
    if amount > 0.0 && amount < 0.01 {
        "<$0.01".to_string()
    } else {
        format!("${amount:.2}")
    }
}

/// The amount where a sum may mix paid and free models: nothing when all were
/// free.
fn paid(amount: f64) -> String {
    if amount > 0.0 {
        dollars(amount)
    } else {
        String::new()
    }
}

/// One name per model: the Go plan's models have had two prefixes.
fn model_name(model: &str) -> String {
    match model.strip_prefix("opencode-go/") {
        Some(id) => format!("opencode/{id}"),
        None => model.to_string(),
    }
}

/// `950`, `12.3k`, `142k`, `1.2M`.
fn tokens(count: u64) -> String {
    let tenths = |unit: u64, name: &str| {
        let tenths = count * 10 / unit;
        if tenths >= 1000 || tenths.is_multiple_of(10) {
            format!("{}{name}", tenths / 10)
        } else {
            format!("{}.{}{name}", tenths / 10, tenths % 10)
        }
    };
    match count {
        0..1_000 => count.to_string(),
        1_000..1_000_000 => tenths(1_000, "k"),
        _ => tenths(1_000_000, "M"),
    }
}

/// The calls of the last [`DAYS`] days: the log's, and before it began those
/// in the saved sessions of every project.
fn recent_calls() -> Vec<Call> {
    let mut calls = usage_log::read();
    let began = calls.first().map_or(i64::MAX, |call| call.at);
    let oldest = SystemTime::now() - Duration::from_secs((DAYS + 1) * 86_400);
    let reaches_back = oldest
        .duration_since(SystemTime::UNIX_EPOCH)
        .is_ok_and(|oldest| i64::try_from(oldest.as_millis()).is_ok_and(|ms| began <= ms));
    if reaches_back {
        return calls;
    }
    let saved = tools::session_files(None)
        .into_iter()
        .filter(|(_, path)| {
            std::fs::metadata(path)
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified >= oldest)
        })
        .flat_map(|(_, path)| session_calls(&path))
        .filter(|call| call.at < began);
    calls.extend(saved);
    calls
}

fn session_calls(path: &Path) -> Vec<Call> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let records = BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<Value>(&line).ok());
    calls_in(records)
}

/// The model calls in a session's records. They carry no time of their own:
/// they get that of the request they answer, or of when the session was last
/// saved when its requests cannot be told apart (after a compaction). A
/// session names one model, the last it used.
fn calls_in(records: impl Iterator<Item = Value>) -> Vec<Call> {
    let mut model = "unknown model".to_string();
    let mut saved = None;
    let mut asked = Vec::new();
    let mut requests = 0_usize;
    let mut used = Vec::<(usize, TokenUsage)>::new();
    for record in records {
        match record["type"].as_str() {
            Some("session_meta") => {
                saved = record["updated_at_ms"].as_i64();
                if let Some(name) = record["model"].as_str() {
                    model = name.to_string();
                }
            }
            Some("prompt_history") => asked.extend(record["timestamp_ms"].as_i64()),
            Some("message") => {
                let message = &record["message"];
                if message["role"] == "user" {
                    requests += 1;
                }
                let count = |key: &str| {
                    let count = message["usage"][key].as_u64().unwrap_or(0);
                    u32::try_from(count).unwrap_or(u32::MAX)
                };
                if message["usage"].is_object() {
                    used.push((
                        requests.saturating_sub(1),
                        TokenUsage {
                            input_tokens: count("input_tokens"),
                            output_tokens: count("output_tokens"),
                            cache_creation_input_tokens: count("cache_creation_input_tokens"),
                            cache_read_input_tokens: count("cache_read_input_tokens"),
                        },
                    ));
                }
            }
            _ => {}
        }
    }
    let matched = asked.len() == requests;
    let last = asked.last().copied().max(saved).unwrap_or(0);
    used.into_iter()
        .map(|(request, usage)| Call {
            at: asked
                .get(request)
                .copied()
                .filter(|_| matched)
                .unwrap_or(last),
            model: model.clone(),
            usage,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call(cached: u32, new: u32) -> TokenUsage {
        TokenUsage {
            input_tokens: new,
            output_tokens: 5,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: cached,
        }
    }

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    #[test]
    fn calls_show_as_columns_of_cached_and_new_tokens() {
        let graph = call_graph(
            &[call(0, 4000), call(4000, 10), call(6000, 2000)],
            80,
            false,
        );
        assert_eq!(
            graph.unwrap(),
            "Context read by each model call   ░ cached  █ new\n\
             \x20     8k │    █\n\
             \x20        │    █\n\
             \x20        │    ░\n\
             \x20        │    ░\n\
             \x20     4k │█ ░ ░\n\
             \x20        │█ ░ ░\n\
             \x20        │█ ░ ░\n\
             \x20        │█ ░ ░\n\
             \x20      0 └─────"
        );
        assert_eq!(call_graph(&[call(0, 10)], 80, false), None);
        assert_eq!(call_graph(&[], 80, false), None);
    }

    #[test]
    fn long_sessions_show_the_latest_calls_within_the_width() {
        let calls = vec![call(10, 10); 300];
        let graph = call_graph(&calls, 60, false).unwrap();
        assert!(graph.contains("(last 48 of 300)"), "{graph}");
        assert!(graph.lines().last().unwrap().ends_with("call 300"));
        assert!(graph.lines().all(|line| line.chars().count() <= 70));
    }

    fn noon(day: u32) -> i64 {
        let noon = date(day).and_hms_opt(12, 0, 0).unwrap();
        let noon = Local.from_local_datetime(&noon).unwrap();
        noon.timestamp_millis()
    }

    #[test]
    fn days_and_models_show_as_bars_with_totals_and_costs() {
        let used = |day, model: &str, input_tokens, output_tokens| Call {
            at: noon(day),
            model: model.to_string(),
            usage: TokenUsage {
                input_tokens,
                output_tokens,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 7,
            },
        };
        let calls = [
            used(9, "opencode-go/one", 500, 500),
            used(10, "opencode/one", 1500, 0),
            used(10, "paid/two", 500, 0),
        ];
        let price_of = |model: &str| match model {
            "paid/two" => Price::Tokens(runtime::ModelPricing {
                input_cost_per_million: 1000.0,
                output_cost_per_million: 0.0,
                cache_creation_cost_per_million: 0.0,
                cache_read_cost_per_million: 0.0,
            }),
            _ => Price::Plan(None),
        };
        let graph = history_graphs(&calls, price_of, date(10), 45, false).unwrap();
        let line = |start: &str| {
            let mut lines = graph.lines();
            lines.find(|line| line.trim().starts_with(start)).unwrap()
        };
        assert_eq!(line("Wed 09 Dec"), "  Wed 09 Dec █████▒▒▒▒ 1k");
        assert_eq!(
            line("Thu 10 Dec"),
            "  Thu 10 Dec █████████████████ 2k · $0.50"
        );
        assert_eq!(line("Tue 08 Dec"), "  Tue 08 Dec ·");
        assert!(line("opencode/one").ends_with(" 2.5k · Go plan"));
        assert!(line("paid/two").ends_with(" 500 · $0.50"));
        assert_eq!(history_graphs(&[], price_of, date(10), 45, false), None);
    }

    #[test]
    fn saved_calls_get_the_time_of_their_request() {
        let user = || json!({"type": "message", "message": {"role": "user"}});
        let reply = || {
            json!({"type": "message", "message": {"role": "assistant",
                "usage": {"input_tokens": 10, "output_tokens": 1, "cache_read_input_tokens": 99}}})
        };
        let asked = |day| json!({"type": "prompt_history", "timestamp_ms": noon(day)});
        let meta = json!({"type": "session_meta", "model": "a/b", "updated_at_ms": noon(9)});
        let days = |records: Vec<Value>| {
            let calls = calls_in(records.into_iter());
            assert!(calls.iter().all(|call| call.model == "a/b"));
            let days = calls.iter().map(|call| day_of(call.at).unwrap());
            days.collect::<Vec<_>>()
        };
        assert_eq!(
            days(vec![
                meta.clone(),
                asked(7),
                asked(8),
                user(),
                reply(),
                reply(),
                user(),
                reply()
            ]),
            [date(7), date(7), date(8)]
        );
        // Compacted: the first request is gone.
        assert_eq!(
            days(vec![meta, asked(7), asked(8), reply(), user(), reply()]),
            [date(9), date(9)]
        );
    }

    #[test]
    fn token_counts_are_short() {
        let shown = [950, 1000, 12_345, 142_999, 999_999, 1_250_000].map(tokens);
        assert_eq!(shown, ["950", "1k", "12.3k", "142k", "999k", "1.2M"]);
    }
}
