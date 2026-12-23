//! An open log.

use bmodal_client::logs::{LogLine, LogScope, LogSource};

use crate::field::TextField;

/// A log being read, and followed while more is coming.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)] // independent switches, each with its key
pub struct LogView {
    /// Tells this log's messages from those of ones closed since.
    pub id: u64,
    /// What it is of.
    pub title: String,
    /// What to load.
    pub scope: LogScope,
    /// Still loading the first lines.
    pub loading: bool,
    /// Why loading or following stopped.
    pub error: Option<String>,
    /// Whether new lines are still coming.
    pub live: bool,
    /// Show only this source.
    pub source: Option<LogSource>,
    /// Show only lines containing this (ignoring case).
    pub filter: TextField,
    /// Show times.
    pub timestamps: bool,
    /// Stay at the newest line.
    pub follow: bool,
    /// First column shown.
    pub left: usize,
    /// Selected line, as an index into the shown ones.
    pub selected: usize,
    /// First line shown on screen, likewise.
    pub top: usize,
    /// Rows on screen (set while drawing).
    pub height: usize,
    lines: Vec<LogLine>,
    shown: Vec<usize>,
    buffer: usize,
}

impl LogView {
    /// An empty log, loading. It keeps the newest `buffer` lines.
    pub fn new(id: u64, title: String, scope: LogScope, timestamps: bool, buffer: usize) -> Self {
        Self {
            id,
            title,
            scope,
            loading: true,
            error: None,
            live: false,
            source: None,
            filter: TextField::new("text to find"),
            timestamps,
            follow: true,
            left: 0,
            selected: 0,
            top: 0,
            height: 0,
            lines: Vec::new(),
            shown: Vec::new(),
            buffer,
        }
    }

    /// How many lines pass the filters, and how many there are.
    pub const fn counts(&self) -> (usize, usize) {
        (self.shown.len(), self.lines.len())
    }

    /// The `i`th shown line.
    pub fn line(&self, i: usize) -> Option<&LogLine> {
        self.shown.get(i).map(|&i| &self.lines[i])
    }

    /// Add new lines, dropping the oldest beyond the buffer.
    pub fn push(&mut self, new: Vec<LogLine>) {
        let needle = self.filter.value().to_lowercase();
        for line in new {
            if matches(&line, self.source, &needle) {
                self.shown.push(self.lines.len());
            }
            self.lines.push(line);
        }
        // Drop in bulk, so a busy log does not shift everything per line.
        if self.lines.len() > self.buffer + self.buffer / 10 {
            let extra = self.lines.len() - self.buffer;
            self.lines.drain(..extra);
            let hidden = self.shown.partition_point(|&i| i < extra);
            self.shown.drain(..hidden);
            for i in &mut self.shown {
                *i -= extra;
            }
            self.selected = self.selected.saturating_sub(hidden);
            self.top = self.top.saturating_sub(hidden);
        }
        self.settle();
    }

    /// Apply the filters again, staying near the selected line.
    pub fn refilter(&mut self) {
        let anchor = self.shown.get(self.selected).copied().unwrap_or(0);
        let needle = self.filter.value().to_lowercase();
        self.shown = (0..self.lines.len())
            .filter(|&i| matches(&self.lines[i], self.source, &needle))
            .collect();
        self.selected = self.shown.partition_point(|&i| i < anchor);
        self.settle();
    }

    /// Move the selection; moving off the last line stops following.
    pub fn move_by(&mut self, rows: isize) {
        self.select(self.selected.saturating_add_signed(rows));
    }

    /// Select a line, following if it is the last.
    pub fn select(&mut self, i: usize) {
        let last = self.shown.len().saturating_sub(1);
        self.selected = i.min(last);
        self.follow = self.selected == last;
        self.settle();
    }

    /// Select the next (or previous) traceback. Whether there was one.
    pub fn find_error(&mut self, forward: bool) -> bool {
        let is_error = |i: &usize| {
            self.line(*i)
                .is_some_and(|l| l.text.contains("Traceback (most recent call last)"))
        };
        let found = if forward {
            (self.selected + 1..self.shown.len()).find(is_error)
        } else {
            (0..self.selected.min(self.shown.len()))
                .rev()
                .find(is_error)
        };
        if let Some(i) = found {
            self.select(i);
            // Tracebacks read downwards: put the start near the top.
            self.top = i.saturating_sub(2);
        }
        found.is_some()
    }

    /// Keep the selection in range and on screen.
    pub fn settle(&mut self) {
        let last = self.shown.len().saturating_sub(1);
        if self.follow {
            self.selected = last;
        }
        self.selected = self.selected.min(last);
        let height = self.height.max(1);
        self.top = self
            .top
            // No blank rows at the end while there are lines to fill them.
            .min(self.shown.len().saturating_sub(height))
            .clamp((self.selected + 1).saturating_sub(height), self.selected);
    }
}

fn matches(line: &LogLine, source: Option<LogSource>, needle: &str) -> bool {
    source.is_none_or(|s| s == line.source)
        && (needle.is_empty() || line.text.to_lowercase().contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, source: LogSource) -> LogLine {
        LogLine {
            time: 1.0,
            source,
            container_id: String::new(),
            call_id: String::new(),
            text: text.to_owned(),
        }
    }

    fn view(texts: &[&str], buffer: usize) -> LogView {
        let mut view = LogView::new(1, String::new(), LogScope::default(), true, buffer);
        view.height = 3;
        view.push(texts.iter().map(|t| line(t, LogSource::Stdout)).collect());
        view
    }

    fn shown(view: &LogView) -> Vec<&str> {
        (0..view.counts().0)
            .filter_map(|i| view.line(i))
            .map(|l| l.text.as_str())
            .collect()
    }

    #[test]
    fn new_lines_are_followed_until_one_scrolls_up() {
        let mut view = view(&["a", "b", "c", "d"], 100);
        assert_eq!((view.selected, view.top), (3, 1));
        view.move_by(-2);
        view.push(vec![line("e", LogSource::Stdout)]);
        assert_eq!((view.selected, view.follow), (1, false));
        view.select(usize::MAX);
        view.push(vec![line("f", LogSource::Stdout)]);
        assert_eq!((view.selected, view.top), (5, 3));
    }

    #[test]
    fn lines_loaded_before_the_first_draw_fill_the_screen() {
        let mut view = LogView::new(1, String::new(), LogScope::default(), true, 100);
        view.push(vec![
            line("a", LogSource::Stdout),
            line("b", LogSource::Stdout),
        ]);
        view.height = 10;
        view.settle();
        assert_eq!((view.selected, view.top), (1, 0));
    }

    #[test]
    fn filters_apply_to_old_and_new_lines() {
        let mut view = view(&["Order 1", "other", "order 2"], 100);
        view.filter.set("ORDER");
        view.refilter();
        view.push(vec![
            line("order 3", LogSource::Stderr),
            line("x", LogSource::Stderr),
        ]);
        assert_eq!(shown(&view), ["Order 1", "order 2", "order 3"]);
        view.source = Some(LogSource::Stderr);
        view.refilter();
        assert_eq!(shown(&view), ["order 3"]);
        view.filter.clear();
        view.source = None;
        view.refilter();
        assert_eq!(view.counts(), (5, 5));
    }

    #[test]
    fn the_buffer_drops_the_oldest_and_keeps_indexes_right() {
        let mut view = view(&["a1", "b", "a2", "b", "a3"], 10);
        view.filter.set("a");
        view.refilter();
        for i in 4..12 {
            view.push(vec![line(&format!("a{i}"), LogSource::Stdout)]);
        }
        assert!(view.counts().1 <= 11);
        let shown = shown(&view);
        assert_eq!(shown.first(), Some(&"a2"));
        assert_eq!(shown.last(), Some(&"a11"));
    }

    #[test]
    fn errors_are_found_in_both_directions() {
        let trace = "Traceback (most recent call last):";
        let mut view = view(&[trace, "x", trace, "y"], 100);
        assert!(!view.find_error(true));
        assert!(view.find_error(false));
        assert_eq!(view.selected, 2);
        assert!(view.find_error(false));
        assert_eq!(view.selected, 0);
        assert!(!view.find_error(false));
    }
}
