//! Host names folded like ClusterShell's node sets: `web-[01-03,07]`,
//! `rack[1-2]-n[1-4]`.

use std::collections::{BTreeMap, BTreeSet};

/// A number of a name: its value, then its length (`07` is not `7`).
type Number = (u64, usize);
/// The numbers a folded name takes at each of its places.
type Block = Vec<BTreeSet<Number>>;

/// The texts around a name's numbers, and these numbers.
fn split(name: &str) -> (Vec<String>, Vec<Number>) {
    let (mut texts, mut numbers) = (vec![String::new()], Vec::new());
    let mut rest = name;
    while let Some(c) = rest.chars().next() {
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        match rest[..digits].parse() {
            Ok(value) => {
                numbers.push((value, digits));
                texts.push(String::new());
                rest = &rest[digits..];
            }
            // no number here, or one too long to count with
            Err(_) => {
                let taken = digits.max(c.len_utf8());
                if let Some(text) = texts.last_mut() {
                    text.push_str(&rest[..taken]);
                }
                rest = &rest[taken..];
            }
        }
    }
    (texts, numbers)
}

fn follows((a, a_len): Number, (b, b_len): Number) -> bool {
    a.checked_add(1) == Some(b)
        && (a_len == b_len || (b_len == a_len + 1 && b.to_string().len() == b_len))
}

fn written((value, len): Number) -> String {
    format!("{value:0len$}")
}

fn folded_numbers(numbers: &BTreeSet<Number>) -> String {
    let mut runs: Vec<(Number, Number)> = Vec::new();
    for number in numbers {
        match runs.last_mut() {
            Some((_, end)) if follows(*end, *number) => *end = *number,
            _ => runs.push((*number, *number)),
        }
    }
    let text = runs
        .iter()
        .map(|(start, end)| {
            if start == end {
                written(*start)
            } else {
                format!("{}-{}", written(*start), written(*end))
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    if numbers.len() == 1 {
        text
    } else {
        format!("[{text}]")
    }
}

/// The blocks differing only at `place` made one.
fn merge(blocks: Vec<Block>, place: usize) -> Vec<Block> {
    let mut merged: BTreeMap<Block, BTreeSet<Number>> = BTreeMap::new();
    for mut block in blocks {
        let numbers = std::mem::take(&mut block[place]);
        merged.entry(block).or_default().extend(numbers);
    }
    merged
        .into_iter()
        .map(|(mut block, numbers)| {
            block[place] = numbers;
            block
        })
        .collect()
}

pub fn fold<'a>(names: impl IntoIterator<Item = &'a String>) -> String {
    let mut patterns: BTreeMap<Vec<String>, BTreeSet<Vec<Number>>> = BTreeMap::new();
    for name in names {
        let (texts, numbers) = split(name);
        patterns.entry(texts).or_default().insert(numbers);
    }
    let mut parts = Vec::new();
    for (texts, names) in patterns {
        let places = texts.len() - 1;
        let mut blocks: Vec<Block> = names
            .into_iter()
            .map(|numbers| numbers.into_iter().map(|n| BTreeSet::from([n])).collect())
            .collect();
        for place in (0..places).rev() {
            blocks = merge(blocks, place);
        }
        blocks.sort();
        for block in blocks {
            let mut part = texts[0].clone();
            for (numbers, text) in block.iter().zip(&texts[1..]) {
                part.push_str(&folded_numbers(numbers));
                part.push_str(text);
            }
            parts.push(part);
        }
    }
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folded(names: &[&str]) -> String {
        fold(&names.iter().map(|n| n.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn names_fold_like_node_sets() {
        assert_eq!(folded(&["node40", "node42", "node41"]), "node[40-42]");
        assert_eq!(folded(&["web-01", "web-02", "web-07"]), "web-[01-02,07]");
        assert_eq!(folded(&["n8", "n9", "n10"]), "n[8-10]");
        assert_eq!(folded(&["n09", "n10"]), "n[09-10]");
        assert_eq!(folded(&["n1", "n01"]), "n[1,01]");
        assert_eq!(folded(&["web-1", "bastion", "db-1"]), "bastion,db-1,web-1");
        assert_eq!(folded(&["a1.lan", "a2.lan"]), "a[1-2].lan");
        assert_eq!(folded(&["10.0.0.1", "10.0.0.2"]), "10.0.0.[1-2]");
        assert_eq!(folded(&["é1", "é2"]), "é[1-2]");
        assert_eq!(
            folded(&["x99999999999999999999999"]),
            "x99999999999999999999999"
        );
        assert_eq!(folded(&[]), "");
    }

    #[test]
    fn several_numbers_fold_together() {
        assert_eq!(
            folded(&["r1-n1", "r1-n2", "r2-n1", "r2-n2"]),
            "r[1-2]-n[1-2]"
        );
        // never more names than given
        assert_eq!(folded(&["r1-n1", "r1-n2", "r2-n1"]), "r1-n[1-2],r2-n1");
    }
}
