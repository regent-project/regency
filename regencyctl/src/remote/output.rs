//! D42 output: `table` (default), `wide`, `json`, `yaml`, `name`.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum Format {
    #[default]
    Table,
    Wide,
    Json,
    Yaml,
    Name,
}

/// One listed object: its id, table cells, and its message for json/yaml.
pub struct Row<T> {
    pub name: String,
    pub cells: Vec<String>,
    /// Extra cells of `-o wide`.
    pub wide: Vec<String>,
    pub item: T,
}

pub fn print<T: Serialize>(
    format: Format,
    headers: &[&str],
    wide_headers: &[&str],
    rows: Vec<Row<T>>,
) -> anyhow::Result<()> {
    match format {
        Format::Json => {
            let items: Vec<&T> = rows.iter().map(|r| &r.item).collect();
            println!("{}", serde_json::to_string_pretty(&items)?);
        }
        Format::Yaml => {
            let items: Vec<&T> = rows.iter().map(|r| &r.item).collect();
            print!("{}", yaml_serde::to_string(&items)?);
        }
        Format::Name => {
            for row in &rows {
                println!("{}", row.name);
            }
        }
        Format::Table | Format::Wide => {
            let wide = format == Format::Wide;
            let mut header: Vec<String> = headers.iter().map(|h| h.to_string()).collect();
            if wide {
                header.extend(wide_headers.iter().map(|h| h.to_string()));
            }
            let lines: Vec<Vec<String>> = rows
                .into_iter()
                .map(|row| {
                    let mut cells = row.cells;
                    if wide {
                        cells.extend(row.wide);
                    }
                    cells
                })
                .collect();
            print!("{}", table(&header, &lines));
        }
    }
    Ok(())
}

/// One object (describe): json/yaml as is, else YAML (readable).
pub fn print_one<T: Serialize>(format: Format, item: &T) -> anyhow::Result<()> {
    match format {
        Format::Json => println!("{}", serde_json::to_string_pretty(item)?),
        _ => print!("{}", yaml_serde::to_string(item)?),
    }
    Ok(())
}

/// Columns padded to their widest cell, upper-case headers (kubectl).
pub fn table(header: &[String], rows: &[Vec<String>]) -> String {
    let columns = header.len();
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(columns) {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let line = |cells: &[String]| {
        let mut text = String::new();
        for (i, width) in widths.iter().enumerate() {
            let cell = cells.get(i).map(String::as_str).unwrap_or("");
            if i + 1 == columns {
                text.push_str(cell);
            } else {
                text.push_str(&format!("{cell:<width$}   "));
            }
        }
        text.trim_end().to_string() + "\n"
    };
    let mut out = line(&header.iter().map(|h| h.to_uppercase()).collect::<Vec<_>>());
    for row in rows {
        out.push_str(&line(row));
    }
    out
}

/// Unix ms → `2026-12-12 10:00:00Z`, `-` for 0.
pub fn when(ms: i64) -> String {
    if ms <= 0 {
        return "-".to_string();
    }
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| at.format("%Y-%m-%d %H:%M:%SZ").to_string())
        .unwrap_or_else(|| "-".to_string())
}

/// `User::"alice"` → `alice`.
pub fn who(principal: &str) -> String {
    match principal.split_once("::") {
        Some((_, name)) => name.trim_matches('"').to_string(),
        None => principal.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_align_their_columns() {
        let text = table(
            &["name".into(), "state".into()],
            &[
                vec!["web-01".into(), "compliant".into()],
                vec!["db".into(), "failed".into()],
            ],
        );
        assert_eq!(
            text,
            "NAME     STATE\nweb-01   compliant\ndb       failed\n"
        );
        assert_eq!(who("User::\"alice\""), "alice");
        assert_eq!(when(0), "-");
        assert_eq!(when(1_800_000_000_000), "2027-01-15 08:00:00Z");
    }
}
