//! Log entries, scopes, and turning Modal's fragments into lines.

use std::collections::BTreeMap;

use bmodal_proto::api;
use serde::Serialize;

use crate::models::Timestamp;

/// Where a log entry came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogSource {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
    /// Modal itself.
    System,
}

impl LogSource {
    fn from_wire(fd: i32) -> Self {
        match api::FileDescriptor::try_from(fd) {
            Ok(api::FileDescriptor::Stderr) => Self::Stderr,
            Ok(api::FileDescriptor::Info) => Self::System,
            _ => Self::Stdout,
        }
    }

    pub(crate) const fn to_wire(self) -> i32 {
        match self {
            Self::Stdout => api::FileDescriptor::Stdout as i32,
            Self::Stderr => api::FileDescriptor::Stderr as i32,
            Self::System => api::FileDescriptor::Info as i32,
        }
    }

    /// The source's name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::System => "system",
        }
    }
}

/// Whose logs, and which of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogScope {
    /// The app (always required by Modal).
    pub app_id: String,
    /// Only this function.
    pub function_id: Option<String>,
    /// Only this call.
    pub call_id: Option<String>,
    /// Only this container.
    pub container_id: Option<String>,
    /// Only this source.
    pub source: Option<LogSource>,
    /// Only entries containing this text.
    pub search: Option<String>,
}

impl LogScope {
    /// Everything an app logs.
    #[must_use]
    pub fn app(app_id: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            ..Self::default()
        }
    }
}

/// One entry as Modal stores it: often a piece of a line, or several lines.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LogEntry {
    pub id: String,
    pub time: Timestamp,
    pub source: LogSource,
    pub container_id: String,
    pub call_id: String,
    pub data: String,
}

pub(crate) fn entries(batch: api::TaskLogsBatch) -> impl Iterator<Item = LogEntry> {
    let (entry_id, task_id) = (batch.entry_id, batch.task_id);
    batch
        .items
        .into_iter()
        .filter(|item| !item.data.is_empty())
        .map(move |item| LogEntry {
            id: entry_id.clone(),
            time: exact_time(&item),
            source: LogSource::from_wire(item.file_descriptor),
            container_id: task_id.clone(),
            call_id: item.function_call_id,
            data: item.data,
        })
}

/// When an entry was logged. Requests round `timestamp` differently, which
/// would make an entry seem newer than itself; the nanoseconds agree.
const fn exact_time(item: &api::TaskLogs) -> Timestamp {
    if item.timestamp_ns == 0 {
        return item.timestamp;
    }
    std::time::Duration::from_nanos(item.timestamp_ns).as_secs_f64()
}

/// One line of a log.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogLine {
    /// When it began.
    pub time: Timestamp,
    /// Where it came from.
    pub source: LogSource,
    /// The container.
    pub container_id: String,
    /// The call, when known.
    pub call_id: String,
    /// The text, without control sequences.
    pub text: String,
}

/// The end of a log.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LogPage {
    /// Oldest first.
    pub lines: Vec<LogLine>,
    /// When its newest entry was logged, to follow it from. Later than the
    /// last line, which has the time its first piece came.
    pub newest: Timestamp,
}

/// Joins entries into lines, keeping each container's streams apart.
#[derive(Debug, Default)]
pub struct Assembler {
    partial: BTreeMap<(String, LogSource), LogLine>,
}

impl Assembler {
    /// Add an entry; whole lines go to `out`.
    pub(crate) fn push(&mut self, entry: &LogEntry, out: &mut Vec<LogLine>) {
        let key = (entry.container_id.clone(), entry.source);
        // Another call's output never continues this one's line.
        if self
            .partial
            .get(&key)
            .is_some_and(|line| line.call_id != entry.call_id)
            && let Some(line) = self.partial.remove(&key)
        {
            out.push(finish(line));
        }
        for piece in entry.data.split_inclusive('\n') {
            let line = self.partial.entry(key.clone()).or_insert_with(|| LogLine {
                time: entry.time,
                source: entry.source,
                container_id: entry.container_id.clone(),
                call_id: entry.call_id.clone(),
                text: String::new(),
            });
            line.text.push_str(piece);
            if piece.ends_with('\n')
                && let Some(line) = self.partial.remove(&key)
            {
                out.push(finish(line));
            }
        }
    }

    /// Give up waiting for the rest of unfinished lines.
    pub fn flush(&mut self, out: &mut Vec<LogLine>) {
        let mut rest: Vec<_> = std::mem::take(&mut self.partial).into_values().collect();
        rest.sort_by(|a, b| a.time.total_cmp(&b.time));
        out.extend(rest.into_iter().map(finish));
    }
}

fn finish(mut line: LogLine) -> LogLine {
    line.text = clean(&line.text);
    line
}

/// Plain text: no escape sequences or control characters (a log must not be
/// able to drive the terminal it is shown in), tabs as spaces, and only what
/// a progress bar's carriage returns left visible.
#[must_use]
pub fn clean(text: &str) -> String {
    let text = text.trim_end_matches(['\n', '\r']);
    let text = text.rsplit('\r').next().unwrap_or(text);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters, then one final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC, DCS and friends: up to BEL or ST.
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// What starts a Python traceback.
pub(crate) const TRACEBACK: &str = "Traceback (most recent call last)";

/// The last traceback in a log and the exception that ended it.
#[must_use]
pub fn last_exception(lines: &[LogLine]) -> Option<(String, Vec<String>)> {
    let start = lines.iter().rposition(|l| l.text.contains(TRACEBACK))?;
    let traceback: Vec<String> = lines[start..].iter().map(|l| l.text.clone()).collect();
    // Frames are indented; the exception is the first line that is not.
    let error = traceback
        .iter()
        .skip(1)
        .find(|l| !l.is_empty() && !l.starts_with(char::is_whitespace))
        .cloned()
        .unwrap_or_else(|| "traceback without an exception".to_owned());
    Some((error, traceback))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(container: &str, source: LogSource, call: &str, data: &str) -> LogEntry {
        LogEntry {
            id: String::new(),
            time: 1.0,
            source,
            container_id: container.to_owned(),
            call_id: call.to_owned(),
            data: data.to_owned(),
        }
    }

    fn assemble(entries: Vec<LogEntry>) -> Vec<String> {
        let (mut assembler, mut out) = (Assembler::default(), Vec::new());
        for e in entries {
            assembler.push(&e, &mut out);
        }
        assembler.flush(&mut out);
        out.into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn fragments_join_within_a_stream_only() {
        use LogSource::{Stderr, Stdout};
        assert_eq!(
            assemble(vec![
                entry("ta-1", Stdout, "fc-1", "hel"),
                entry("ta-2", Stdout, "fc-2", "other\n"),
                entry("ta-1", Stderr, "fc-1", "warn\n"),
                entry("ta-1", Stdout, "fc-1", "lo\nnext\ntail"),
            ]),
            ["other", "warn", "hello", "next", "tail"]
        );
        assert_eq!(
            assemble(vec![
                entry("ta-1", Stdout, "fc-1", "cut off"),
                entry("ta-1", Stdout, "fc-2", "new call\n"),
            ]),
            ["cut off", "new call"]
        );
    }

    #[test]
    fn an_entry_has_one_time_however_it_was_requested() {
        let item = |timestamp| api::TaskLogs {
            data: "x".to_owned(),
            timestamp,
            timestamp_ns: 1_700_000_000_123_456_789,
            ..Default::default()
        };
        let time = |timestamp| exact_time(&item(timestamp)).to_bits();
        assert_eq!(time(1_700_000_000.123_456), time(1_700_000_000.123_457));
    }

    #[test]
    fn control_sequences_are_removed() {
        assert_eq!(clean("\u{1b}[31mred\u{1b}[0m\n"), "red");
        assert_eq!(clean("a\u{1b}]0;title\u{7}b\u{1b}]8;;x\u{1b}\\c"), "abc");
        assert_eq!(clean("10%\r55%\r100%\n"), "100%");
        assert_eq!(clean("a\tb\u{8}\r\n"), "a    b");
    }

    #[test]
    fn the_last_exception_wins() {
        let lines: Vec<LogLine> = [
            "Traceback (most recent call last):",
            "  File \"a.py\", line 1, in f",
            "KeyError: 'x'",
            "During handling of the above exception, another exception occurred:",
            "Traceback (most recent call last):",
            "  File \"b.py\", line 2, in g",
            "    raise ValueError",
            "ValueError: bad input",
            "LINE 2: detail",
        ]
        .iter()
        .map(|text| LogLine {
            time: 0.0,
            source: LogSource::Stderr,
            container_id: String::new(),
            call_id: String::new(),
            text: (*text).to_owned(),
        })
        .collect();
        let (error, traceback) = last_exception(&lines).unwrap();
        assert_eq!(error, "ValueError: bad input");
        assert_eq!(traceback.len(), 5);
        assert_eq!(last_exception(&lines[..0]), None);
    }
}
