//! Layer 5, the decisions. No clocks, files or processes in here: what was
//! observed goes in, one verdict comes out. No language model decides anything.

use std::time::{Duration, Instant};

/// A unit that dies sooner than this did not get going: blame the house.
const EARLY: Duration = Duration::from_secs(20);
/// Trouble text must have sat on a still screen this long.
const TROUBLE_QUIET: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub stall: Duration,
    pub budget: Option<u64>,
    /// Same call this many times in the last twice as many: spinning. 0 is off.
    pub spin: u32,
    /// This many calls in a row with no edit or write: drifting. 0 is off.
    pub drift: u32,
    /// A reporting unit this long without a word from its model has a hung request.
    pub hang: Duration,
    /// The longest one tool call may run.
    pub tool_max: Duration,
    /// How long a question for the owner holds a unit before it moves on.
    pub prompt_grace: Duration,
    /// The longest one try may take, whatever its screen shows.
    pub try_max: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            stall: Duration::from_secs(600),
            budget: None,
            spin: 0,
            drift: 0,
            hang: Duration::from_secs(720),
            tool_max: Duration::from_secs(45 * 60),
            prompt_grace: Duration::from_secs(5 * 60),
            try_max: Duration::from_secs(3 * 3600),
        }
    }
}

/// One finished tool call, hashed from name, input and result.
#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    pub hash: &'a str,
    pub tool: &'a str,
}

#[derive(Debug, Clone, Default)]
pub struct Seen<'a> {
    pub done: bool,
    pub exit: Option<i32>,
    /// Why h1 or a person killed it, if they did.
    pub killed: Option<&'a str>,
    pub age: Duration,
    /// How long the screen has not changed.
    pub quiet: Duration,
    pub tokens: Option<u64>,
    pub compacted: bool,
    /// The house's failure text found on the screen.
    pub trouble: Option<&'a str>,
    /// A question only the owner may answer, found on the screen.
    pub prompt: Option<&'a str>,
    /// Time since a unit that reports itself, and says it is working, last did.
    pub silent: Option<Duration>,
    /// A tool call has started and not yet ended.
    pub tool_running: bool,
    /// Recent finished calls, oldest first.
    pub calls: &'a [Call<'a>],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Keep,
    Done,
    /// Half its health is gone: ask it to compact.
    Compact,
    /// Killed in action: replace it.
    Kia(String),
    /// The provider failed: rest the house and go to the next one.
    HouseDown(String),
    /// Stopped at a question: leave it running and show it. h1 never answers.
    Owner(String),
}

pub fn decide(seen: &Seen, limits: &Limits) -> Verdict {
    if seen.done {
        return Verdict::Done;
    }
    if let Some(code) = seen.exit {
        return match seen.killed {
            Some(why) => Verdict::Kia(why.to_owned()),
            None if seen.age < EARLY && code != 0 => {
                Verdict::HouseDown(format!("died on start with code {code}"))
            }
            None => Verdict::Kia(format!("exited with code {code} before it was done")),
        };
    }
    if let Some(text) = seen.prompt
        && seen.quiet >= TROUBLE_QUIET
    {
        // Never answered. After a while the next house gets the job instead.
        return if seen.quiet >= limits.prompt_grace {
            Verdict::HouseDown(format!("held at \"{text}\", which only the owner answers"))
        } else {
            Verdict::Owner(format!("waiting on the owner: \"{text}\""))
        };
    }
    if seen.age >= limits.try_max {
        return Verdict::Kia(format!("no result after {}s", seen.age.as_secs()));
    }
    if seen.tool_running {
        // A long build or test says nothing; only an endless one is stuck.
        // Stale trouble text and finished-call patterns wait for it to end.
        let limit = limits.tool_max.max(limits.stall);
        if seen.silent.unwrap_or(seen.quiet) >= limit {
            return Verdict::Kia(format!("a tool call ran over {}s", limit.as_secs()));
        }
        return Verdict::Keep;
    }
    if let Some(text) = seen.trouble
        && seen.quiet >= TROUBLE_QUIET
    {
        return Verdict::HouseDown(format!("provider said \"{text}\""));
    }
    if let (Some(used), Some(budget)) = (seen.tokens, limits.budget) {
        if used >= budget {
            return Verdict::Kia(format!("out of health: {used} of {budget} tokens"));
        }
        if used >= budget / 2 && !seen.compacted {
            return Verdict::Compact;
        }
    }
    if limits.spin > 0 {
        let spin = limits.spin as usize;
        let window = &seen.calls[seen.calls.len().saturating_sub(2 * spin)..];
        for call in window {
            let n = window.iter().filter(|c| c.hash == call.hash).count();
            if n >= spin {
                return Verdict::Kia(format!(
                    "spinning: {} gave the same result {n} times",
                    call.tool
                ));
            }
        }
    }
    if limits.drift > 0 {
        let drift = limits.drift as usize;
        if seen.calls.len() >= drift
            && seen.calls[seen.calls.len() - drift..].iter().all(|c| {
                !c.tool.eq_ignore_ascii_case("edit") && !c.tool.eq_ignore_ascii_case("write")
            })
        {
            return Verdict::Kia(format!(
                "drifting: {drift} tool calls with no edit or write"
            ));
        }
    }
    if let Some(silent) = seen.silent
        && silent >= limits.stall.max(limits.hang)
    {
        return Verdict::HouseDown(format!("no reply for {}s", silent.as_secs()));
    }
    if seen.quiet >= limits.stall {
        return Verdict::Kia(format!("stalled: nothing for {}s", seen.quiet.as_secs()));
    }
    Verdict::Keep
}

#[derive(Debug, Clone)]
pub struct Slot {
    pub name: String,
    pub slots: u32,
    pub busy: u32,
    /// Rested until then.
    pub down_until: Option<Instant>,
    /// Provider failures in a row; a win or five good minutes clears it.
    pub failures: u32,
    /// Passed its probe; houses without a probe are always ready.
    pub ready: bool,
}

/// Provider capacity. A unit takes a slot or waits.
#[derive(Debug, Clone, Default)]
pub struct Houses(pub Vec<Slot>);

impl Houses {
    pub fn get(&mut self, name: &str) -> Option<&mut Slot> {
        self.0.iter_mut().find(|h| h.name == name)
    }

    pub fn is_down(slot: &Slot, now: Instant) -> bool {
        slot.down_until.is_some_and(|t| now < t)
    }

    /// Take a slot in the first house of the ladder that can have one.
    pub fn take(&mut self, ladder: &[String], now: Instant) -> Option<String> {
        for name in ladder {
            if let Some(h) = self.get(name)
                && h.ready
                && !Houses::is_down(h, now)
                && h.busy < h.slots
            {
                h.busy += 1;
                return Some(h.name.clone());
            }
        }
        None
    }

    /// Why no house in the ladder can take a unit now, for its note.
    /// Cooling is named first: it is the wait with a known end.
    pub fn why_waiting(&self, ladder: &[String], now: Instant) -> String {
        for name in ladder {
            if let Some(h) = self.0.iter().find(|h| &h.name == name)
                && let Some(until) = h.down_until
                && now < until
            {
                return format!(
                    "waiting: house {} cooling {}s",
                    h.name,
                    (until - now).as_secs().max(1)
                );
            }
        }
        for name in ladder {
            if let Some(h) = self.0.iter().find(|h| &h.name == name) {
                if !h.ready {
                    return format!("waiting: house {} not ready", h.name);
                }
                if h.busy >= h.slots {
                    return format!("waiting: house {} full", h.name);
                }
            }
        }
        "waiting: no house available".into()
    }

    pub fn release(&mut self, name: &str) {
        if let Some(h) = self.get(name) {
            h.busy = h.busy.saturating_sub(1);
        }
    }

    pub fn rest(&mut self, name: &str, until: Instant) {
        if let Some(h) = self.get(name) {
            h.down_until = Some(until);
        }
    }

    /// Count one more provider failure in a row and rest the house.
    /// Returns how long it rests.
    pub fn fail(
        &mut self,
        name: &str,
        cooldown: Duration,
        reset: Option<Duration>,
        now: Instant,
    ) -> Option<Duration> {
        let h = self.get(name)?;
        h.failures = h.failures.saturating_add(1);
        let rest = rest_length(h.failures, cooldown, reset);
        h.down_until = Some(now + rest);
        Some(rest)
    }

    /// The house ran well: the row of failures ends.
    pub fn clear_failures(&mut self, name: &str) {
        if let Some(h) = self.get(name) {
            h.failures = 0;
        }
    }
}

/// How long a house rests after a provider failure. A named reset rests
/// until a minute past it; otherwise the cooldown doubles for each failure
/// in a row, at most an hour. No single rest is over two hours: after it,
/// try again, so an overnight run outwaits any limit.
pub fn rest_length(failures: u32, cooldown: Duration, reset: Option<Duration>) -> Duration {
    const HOUR: Duration = Duration::from_secs(3600);
    if let Some(reset) = reset {
        return reset.saturating_add(Duration::from_secs(60)).min(2 * HOUR);
    }
    let doublings = failures.saturating_sub(1).min(20);
    cooldown.saturating_mul(1u32 << doublings).min(HOUR)
}

#[cfg(test)]
mod rest_length_tests {
    use super::rest_length;
    use std::time::Duration;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn reset_rests_a_minute_past_it_capped_at_two_hours() {
        assert_eq!(rest_length(1, secs(120), Some(secs(7800))), secs(7200));
        assert_eq!(rest_length(3, secs(120), Some(secs(2100))), secs(2160));
        assert_eq!(rest_length(1, secs(120), Some(secs(90))), secs(150));
    }

    #[test]
    fn cooldown_doubles_per_failure_capped_at_an_hour() {
        assert_eq!(rest_length(1, secs(120), None), secs(120));
        assert_eq!(rest_length(2, secs(120), None), secs(240));
        assert_eq!(rest_length(3, secs(120), None), secs(480));
        assert_eq!(rest_length(6, secs(120), None), secs(3600));
        assert_eq!(rest_length(99, secs(120), None), secs(3600));
        assert_eq!(rest_length(1, secs(7200), None), secs(3600));
    }
}

/// How long the screen says to wait for a provider limit to reset.
/// `now_local_secs_of_day` is local wall-clock time, for reset clock times.
pub fn reset_in(screen: &str, now_local_secs_of_day: u64) -> Option<Duration> {
    // Wrapped terminal lines and odd spacing (newlines, NBSP, runs of
    // spaces) must not hide a trigger phrase.
    let text = screen
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("a.m.", "am")
        .replace("p.m.", "pm");
    // Latest mention wins: scrollback keeps stale limit lines above new ones.
    let mut best: Option<(usize, Duration)> = None;
    for trigger in [
        "resets in",
        "reset in",
        "try again in",
        "try again after",
        "retry after",
        "retry in",
        "reset after",
        "resets after",
        "retry-after",
    ] {
        for (at, _) in text.match_indices(trigger) {
            // Not inside another word: "presets in 2h" is not a limit.
            if text[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphabetic())
            {
                continue;
            }
            if let Some(wait) =
                parse_reset_duration(&text[at + trigger.len()..], trigger == "retry-after")
                && best.is_none_or(|(seen_at, _)| at > seen_at)
            {
                best = Some((at, wait));
            }
        }
    }
    for trigger in ["resets", "reset", "try again at", "available again at"] {
        for (at, _) in text.match_indices(trigger) {
            if text[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphabetic())
            {
                continue;
            }
            if let Some(wait) =
                parse_reset_clock(&text[at + trigger.len()..], now_local_secs_of_day)
                && best.is_none_or(|(seen_at, _)| at > seen_at)
            {
                best = Some((at, wait));
            }
        }
    }
    best.map(|(_, wait)| wait)
}

fn parse_reset_duration(mut rest: &str, bare_seconds: bool) -> Option<Duration> {
    // No provider limit outlasts this; a larger stated wait is still a
    // wait, so cap it instead of overflowing or dropping it to None.
    const CAP: Duration = Duration::from_secs(30 * 86_400);
    let mut total = Duration::ZERO;
    let mut parts = 0;
    loop {
        rest = rest.trim_start_matches([' ', '\t', ':', ',']);
        if parts > 0
            && let Some(after) = rest.strip_prefix("and ")
        {
            rest = after.trim_start();
        }
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 {
            break;
        }
        let value: u64 = rest[..digits].parse().unwrap_or(u64::MAX);
        rest = &rest[digits..];
        let mut fraction = "";
        if let Some(after) = rest.strip_prefix('.')
            && after.chars().next().is_some_and(|c| c.is_ascii_digit())
        {
            let count = after.chars().take_while(char::is_ascii_digit).count();
            fraction = &after[..count.min(18)];
            rest = &after[count..];
        }
        rest = rest.trim_start();
        let letters = rest.chars().take_while(char::is_ascii_alphabetic).count();
        let multiplier = match &rest[..letters] {
            "d" | "day" | "days" => 86_400,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            "" if bare_seconds && parts == 0 => 1,
            _ if parts == 0 => return None,
            _ => break,
        };
        let Some(secs) = value.checked_mul(multiplier) else {
            return Some(CAP);
        };
        let mut part = Duration::from_secs(secs);
        if !fraction.is_empty() {
            let scale = 10u128.checked_pow(fraction.len() as u32)?;
            let nanos =
                fraction.parse::<u128>().ok()? * u128::from(multiplier) * 1_000_000_000 / scale;
            let Ok(nanos) = u64::try_from(nanos) else {
                return Some(CAP);
            };
            let Some(sum) = part.checked_add(Duration::from_nanos(nanos)) else {
                return Some(CAP);
            };
            part = sum;
        }
        let Some(sum) = total.checked_add(part) else {
            return Some(CAP);
        };
        total = sum;
        if total >= CAP {
            return Some(CAP);
        }
        parts += 1;
        rest = &rest[letters..];
    }
    (parts > 0).then_some(total)
}

fn parse_reset_clock(rest: &str, now_local_secs_of_day: u64) -> Option<Duration> {
    let mut rest = rest.trim_start_matches([' ', '\t', ':']);
    let mut tomorrow = false;
    if let Some(after) = rest.strip_prefix("tomorrow")
        && after.chars().next().is_none_or(|c| c.is_whitespace())
    {
        tomorrow = true;
        rest = after.trim_start();
    }
    if let Some(after) = rest.strip_prefix("at")
        && after.chars().next().is_none_or(|c| c.is_whitespace())
    {
        rest = after.trim_start();
    }
    let hour_digits = rest.chars().take_while(char::is_ascii_digit).count();
    if hour_digits == 0 || hour_digits > 2 {
        return None;
    }
    let mut hour: u64 = rest[..hour_digits].parse().ok()?;
    rest = &rest[hour_digits..];
    let mut minute = 0;
    if let Some(after) = rest.strip_prefix(':') {
        let two = after.get(..2)?;
        if !two.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        minute = two.parse::<u64>().ok()?;
        rest = after[2..].trim_start();
    } else {
        // "resets 3pm": without minutes, only am or pm makes it a time.
        rest = rest.trim_start();
        if !rest.starts_with("am") && !rest.starts_with("pm") {
            return None;
        }
    }
    if minute > 59 {
        return None;
    }
    if let Some(after) = rest.strip_prefix("am") {
        if !(1..=12).contains(&hour)
            || after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            return None;
        }
        hour %= 12;
    } else if let Some(after) = rest.strip_prefix("pm") {
        if !(1..=12).contains(&hour)
            || after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            return None;
        }
        hour = hour % 12 + 12;
    } else if hour > 23 {
        return None;
    }
    let target = hour * 3600 + minute * 60;
    let now = now_local_secs_of_day % 86_400;
    if tomorrow {
        Some(Duration::from_secs(target + 86_400 - now))
    } else {
        Some(Duration::from_secs((target + 86_400 - now) % 86_400))
    }
}

#[cfg(test)]
mod reset_in_tests {
    use super::reset_in;
    use std::time::Duration;

    #[test]
    fn reads_a_clock_time_without_minutes() {
        let noon = 12 * 3600;
        assert_eq!(
            reset_in("session limit · resets 3pm", noon),
            Some(Duration::from_secs(3 * 3600))
        );
        assert_eq!(reset_in("resets 3 files", noon), None);
    }

    #[test]
    fn reads_provider_clock_wordings() {
        assert_eq!(
            reset_in("try again at 5:30 PM", 16 * 3600),
            Some(Duration::from_secs(5_400))
        );
        assert_eq!(
            reset_in("available again at 14:05", 13 * 3600),
            Some(Duration::from_secs(3_900))
        );
        assert_eq!(
            reset_in("Resets at 9pm (Europe/London)", 20 * 3600),
            Some(Duration::from_secs(3_600))
        );
        assert_eq!(
            reset_in("resets 12am", 23 * 3600),
            Some(Duration::from_secs(3_600))
        );
    }

    #[test]
    fn reads_relative_reset_times() {
        assert_eq!(
            reset_in("Usage limit reached; resets in 2h 10m", 0),
            Some(Duration::from_secs(7_800))
        );
        assert_eq!(
            reset_in("Please try again in 35 minutes.", 0),
            Some(Duration::from_secs(2_100))
        );
        assert_eq!(
            reset_in("Rate limited: retry after 90s", 0),
            Some(Duration::from_secs(90))
        );
    }

    #[test]
    fn reads_fractional_and_header_durations() {
        assert_eq!(
            reset_in("try again in 6m23.456s", 0),
            Some(Duration::from_millis(383_456))
        );
        assert_eq!(
            reset_in("retry after 1.5s", 0),
            Some(Duration::from_millis(1_500))
        );
        assert_eq!(
            reset_in("reset after 45s", 0),
            Some(Duration::from_secs(45))
        );
        assert_eq!(
            reset_in("retry-after: 120", 0),
            Some(Duration::from_secs(120))
        );
    }

    #[test]
    fn reads_clock_reset_times_as_the_next_local_time() {
        assert_eq!(
            reset_in("Your limit resets 11:30am", 10 * 3600),
            Some(Duration::from_secs(5_400))
        );
        assert_eq!(
            reset_in("Your limit resets at 14:00", 13 * 3600),
            Some(Duration::from_secs(3_600))
        );
        assert_eq!(
            reset_in("Your limit resets at 14:00", 15 * 3600),
            Some(Duration::from_secs(23 * 3600))
        );
    }

    #[test]
    fn reads_day_and_tomorrow_resets() {
        assert_eq!(
            reset_in("resets in 4 days", 0),
            Some(Duration::from_secs(345_600))
        );
        assert_eq!(
            reset_in("resets in 1 day 3 hours", 0),
            Some(Duration::from_secs(97_200))
        );
        assert_eq!(
            reset_in("resets tomorrow at 9:00", 12 * 3600),
            Some(Duration::from_secs(75_600))
        );
        assert_eq!(
            reset_in("resets tomorrow at 9:00", 8 * 3600),
            Some(Duration::from_secs(90_000))
        );
    }

    #[test]
    fn huge_durations_cap_instead_of_panicking_or_vanishing() {
        let cap = Duration::from_secs(30 * 86_400);
        assert_eq!(reset_in("resets in 18446744073709551615.5s", 0), Some(cap));
        assert_eq!(
            reset_in("resets in 99999999999999999999999999 days", 0),
            Some(cap)
        );
        assert_eq!(reset_in("resets in 99999999999999999999999999", 0), None);
    }

    #[test]
    fn reads_odd_spacing_around_trigger_words() {
        let two_hours = Some(Duration::from_secs(7_200));
        assert_eq!(reset_in("resets  in   2h", 0), two_hours);
        assert_eq!(reset_in("resets in\n2h", 0), two_hours);
        assert_eq!(reset_in("resets\u{00a0}in\u{00a0}2h", 0), two_hours);
        assert_eq!(
            reset_in("try again\nin 35 minutes", 0),
            Some(Duration::from_secs(2_100))
        );
        assert_eq!(
            reset_in("session limit \u{00b7} resets\n3pm", 12 * 3600),
            Some(Duration::from_secs(3 * 3600))
        );
    }

    #[test]
    fn reads_dotted_am_pm() {
        let noon = 12 * 3600;
        assert_eq!(
            reset_in("resets 3 p.m.", noon),
            Some(Duration::from_secs(3 * 3600))
        );
        assert_eq!(
            reset_in("resets at 3:00 p.m.", noon),
            Some(Duration::from_secs(3 * 3600))
        );
        assert_eq!(
            reset_in("resets at 3:00 a.m.", noon),
            Some(Duration::from_secs(15 * 3600))
        );
    }

    #[test]
    fn ignores_trigger_inside_another_word() {
        assert_eq!(reset_in("the presets in 2h will expire", 0), None);
        assert_eq!(reset_in("loaded preset 3pm", 12 * 3600), None);
        assert_eq!(
            reset_in("limit resets in 2h", 0),
            Some(Duration::from_secs(7_200))
        );
    }

    #[test]
    fn reads_twelve_am_and_pm() {
        assert_eq!(
            reset_in("resets 12pm", 6 * 3600),
            Some(Duration::from_secs(6 * 3600))
        );
        assert_eq!(
            reset_in("resets 12am", 6 * 3600),
            Some(Duration::from_secs(18 * 3600))
        );
        assert_eq!(
            reset_in("resets at 12:30 pm", 6 * 3600),
            Some(Duration::from_secs(6 * 3600 + 1800))
        );
        assert_eq!(
            reset_in("resets at 12:30 am", 18 * 3600),
            Some(Duration::from_secs(6 * 3600 + 1800))
        );
    }

    #[test]
    fn newest_mention_on_screen_wins() {
        // Scrollback keeps the old limit line above the new one.
        assert_eq!(
            reset_in("limit resets in 5h\nretrying\nlimit resets in 10m", 0),
            Some(Duration::from_secs(600))
        );
        assert_eq!(
            reset_in("resets 3pm\nlater: resets in 10m", 12 * 3600),
            Some(Duration::from_secs(600))
        );
    }

    #[test]
    fn ignores_text_without_a_reset_time() {
        for screen in [
            "resets in the morning",
            "try again in a bit",
            "retry after lunch",
            "resets at 25:00",
            "resets at 11:60",
            "2h 10m of work remains",
            "the limit resets eventually",
            "git reset HEAD 3",
            "password reset at https://x",
            "reset in the config 5",
            "resets 25:00",
        ] {
            assert_eq!(reset_in(screen, 0), None, "{screen}");
        }
    }
}
