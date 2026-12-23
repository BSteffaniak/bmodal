//! Tables and JSON.

use std::io::{self, Write as _};

use serde::Serialize;

/// The local UTC offset.
pub type Offset = bmodal_client::format::Offset;

/// Print a value as JSON.
pub fn json(value: &impl Serialize) -> anyhow::Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, value)?;
    writeln!(out)?;
    Ok(())
}

/// Print one line.
pub fn line(text: &str) -> anyhow::Result<()> {
    writeln!(io::stdout().lock(), "{text}")?;
    Ok(())
}

/// Print rows with aligned columns.
pub fn table(headers: &[&str], rows: &[Vec<String>]) -> anyhow::Result<()> {
    let mut out = io::stdout().lock();
    for row in render(headers, rows) {
        writeln!(out, "{row}")?;
    }
    Ok(())
}

fn render(headers: &[&str], rows: &[Vec<String>]) -> Vec<String> {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let format = |cells: Vec<&str>| {
        let padded: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        padded.join("  ").trim_end().to_owned()
    };
    std::iter::once(format(headers.to_vec()))
        .chain(
            rows.iter()
                .map(|row| format(row.iter().map(String::as_str).collect())),
        )
        .collect()
}

/// Whether stdout was closed by whoever was reading it.
pub fn is_broken_pipe(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
            || cause
                .downcast_ref::<serde_json::Error>()
                .is_some_and(|e| e.io_error_kind() == Some(io::ErrorKind::BrokenPipe))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_align() {
        let rows = vec![
            vec!["orders".to_owned(), "3".to_owned()],
            vec!["é".to_owned(), "12".to_owned()],
        ];
        assert_eq!(
            render(&["APP", "N"], &rows),
            ["APP     N", "orders  3", "é       12"]
        );
    }
}
