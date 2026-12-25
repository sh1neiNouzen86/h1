//! Secret values are taken out of a screen cell by cell. A screen breaks
//! text into rows and colour runs, so replacing in the finished string misses
//! a secret that wraps or changes colour midway.

use crate::mux::Run;
use std::collections::HashSet;

/// A part of a secret this long is masked where the screen cuts it off: the
/// start at the end of the screen, or the end at its top.
const PART: usize = 6;

/// (row, column) of one character.
type At = (usize, usize);

/// What a wrapping program puts around its text: blanks and box edges.
fn edge(c: char) -> bool {
    c == ' ' || "│┃║|▌▐▏▕┆┊╎╏".contains(c)
}

/// The cells holding `secret` from `start`, if the screen spells it there.
/// With `cut`, the screen may end after [`PART`] characters of it.
fn spelled(rows: &[Vec<char>], start: At, secret: &[char], cut: bool) -> Option<Vec<At>> {
    // Depth first: (row, column, characters spelled, cells used before it).
    let mut todo = vec![(start.0, start.1, 0, 0, None::<At>)];
    let mut seen = HashSet::new();
    let mut cells: Vec<At> = Vec::new();
    while let Some((r, c, n, used, took)) = todo.pop() {
        cells.truncate(used);
        cells.extend(took);
        if n == secret.len() {
            return Some(cells);
        }
        if !seen.insert((r, c, n)) {
            continue;
        }
        let row = &rows[r];
        let used = cells.len();
        // A very short value is matched within its row only: it is too
        // likely to turn up by chance across two.
        if n > 0 && secret.len() >= PART && row[c.min(row.len())..].iter().all(|&x| edge(x)) {
            // Blanks at the break are trimmed away or are only padding.
            let blank = secret[n..].iter().take_while(|x| x.is_whitespace()).count();
            match rows.get(r + 1) {
                Some(next) => {
                    let lead = next.iter().take_while(|&&x| edge(x)).count();
                    for skip in 0..=blank {
                        for col in 0..=lead {
                            todo.push((r + 1, col, n + skip, used, None));
                        }
                    }
                }
                None if cut && n >= PART => return Some(cells),
                None => {}
            }
        }
        let Some(&x) = row.get(c) else { continue };
        // The second cell of a wide character reads as a blank.
        if n > 0 && x == ' ' && !secret[n - 1].is_ascii() {
            todo.push((r, c + 1, n, used, None));
        }
        if x == secret[n] {
            todo.push((r, c + 1, n + 1, used, Some((r, c))));
        }
    }
    None
}

/// Mask every secret the screen spells, keeping each row's runs and styles.
pub(crate) fn mask(screen: &mut [Vec<Run>], secrets: &[String]) {
    let mut rows: Vec<Vec<char>> = screen
        .iter()
        .map(|row| row.iter().flat_map(|run| run.t.chars()).collect())
        .collect();
    // Empty rows at the bottom are not part of the text.
    while rows.last().is_some_and(|r| r.iter().all(|&c| c == ' ')) {
        rows.pop();
    }
    let mut secrets: Vec<Vec<char>> = secrets.iter().map(|s| s.chars().collect()).collect();
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.dedup();
    let mut found: Vec<Vec<At>> = Vec::new();
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        let cut = secret.len() > PART;
        for (r, row) in rows.iter().enumerate() {
            for (c, &x) in row.iter().enumerate() {
                if x == secret[0] {
                    found.extend(spelled(&rows, (r, c), secret, cut));
                }
            }
        }
        // Its start scrolled off the top, and the rest is still there.
        let Some(top) = rows.first() else { continue };
        let lead = top.iter().take_while(|&&x| edge(x)).count();
        for from in 1..=secret.len().saturating_sub(PART) {
            for col in 0..=lead {
                found.extend(spelled(&rows, (0, col), &secret[from..], false));
            }
        }
    }
    if found.is_empty() {
        return;
    }
    // One character of the mask per cell, so the columns stay where they were.
    let mut put: Vec<Vec<Option<String>>> = rows.iter().map(|r| vec![None; r.len()]).collect();
    for cells in found {
        let short = cells.len() < "<secret>".len();
        let mut mark = "<secret>".chars();
        let mut first = true;
        for (r, c) in cells {
            if put[r][c].is_some() {
                continue;
            }
            put[r][c] = Some(match (short, first) {
                (true, true) => "<secret>".into(),
                (true, false) => String::new(),
                (false, _) => mark.next().unwrap_or('*').into(),
            });
            first = false;
        }
    }
    for (row, put) in screen.iter_mut().zip(put) {
        let mut col = 0;
        for run in row {
            let mut text = String::with_capacity(run.t.len());
            for c in run.t.chars() {
                match put.get(col).and_then(Option::as_ref) {
                    Some(mark) => text.push_str(mark),
                    None => text.push(c),
                }
                col += 1;
            }
            run.t = text;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masked(rows: &[&str], secret: &str) -> String {
        let run = |t: &&str| {
            vec![Run {
                t: (*t).to_owned(),
                f: None,
                b: None,
                bold: false,
            }]
        };
        let mut screen: Vec<Vec<Run>> = rows.iter().map(run).collect();
        mask(&mut screen, &[secret.to_owned()]);
        let lines: Vec<&str> = screen.iter().map(|r| r[0].t.as_str()).collect();
        lines.join("\n")
    }

    #[test]
    fn breaks_in_and_around_a_secret() {
        // The blank at the break was trimmed.
        assert_eq!(
            masked(&["pw made up", "words here!"], "made up words here"),
            "pw <secret\n>*********!"
        );
        // A value with its own line break.
        assert_eq!(
            masked(&["made-AAAA", "made-BBBB"], "made-AAAA\nmade-BBBB"),
            "<secret>*\n*********"
        );
        // Still being printed: only its start is on the screen.
        assert_eq!(
            masked(&["k made-up-012", ""], "made-up-0123456789"),
            "k <secret>***\n"
        );
        // Wide characters take two cells.
        assert_eq!(masked(&["ké y secret1 z"], "é y"), "k<secret> secret1 z");
    }

    #[test]
    fn what_only_looks_alike_is_left() {
        // Too short to follow across rows.
        assert_eq!(masked(&["ab", "cd"], "abcd"), "ab\ncd");
        assert_eq!(masked(&["a abcd b"], "abcd"), "a <secret> b");
        assert_eq!(masked(&["made-", "other"], "made-up-0123"), "made-\nother");
    }
}
