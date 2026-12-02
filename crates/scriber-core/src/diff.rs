//! The word-level changes from one text to another, for showing what cleanup
//! (or an edit) changed in a transcript: [`diff`]. A pure function, aligned
//! by the same longest common subsequence as [`crate::learn`]'s runs.
//!
//! A word is a whitespace-separated piece compared exactly (case and
//! punctuation count); each keeps the whitespace after it, so joining the
//! kept and inserted runs gives the new text back (less any leading
//! whitespace), paragraph breaks included.

use crate::learn::lcs_table;
use crate::model::{Change, ChangeKind};

/// The most cells the aligner's table may have: the words of the two
/// middles (after the common start and end) multiplied. Past it the middle
/// shows as one deletion and one insertion, so a long rewritten transcript
/// costs at most this much memory.
pub const MAX_CELLS: usize = 4_000_000;

/// One word of a text, with the whitespace that follows it.
struct Piece<'a> {
    word: &'a str,
    text: String,
}

/// The words of `text`, each with the whitespace after it; leading
/// whitespace is dropped.
fn pieces(text: &str) -> Vec<Piece<'_>> {
    let mut out: Vec<Piece<'_>> = Vec::new();
    for part in text.split_inclusive(char::is_whitespace) {
        let word = part.trim_end();
        if word.is_empty() {
            if let Some(last) = out.last_mut() {
                last.text.push_str(part);
            }
        } else {
            out.push(Piece {
                word,
                text: part.to_string(),
            });
        }
    }
    out
}

/// Adds `text` to the changes as `kind`, joining it to the last run when
/// that is the same kind.
fn push(out: &mut Vec<Change>, kind: ChangeKind, text: &str) {
    match out.last_mut() {
        Some(last) if last.kind == kind => last.text.push_str(text),
        _ => out.push(Change {
            kind,
            text: text.to_string(),
        }),
    }
}

/// Adds a replaced stretch: the words that went, then the words that came.
/// A deletion never runs into its neighbours: after a run that does not end
/// in whitespace (the new text's last word) it starts with one space, and
/// when it does not end in whitespace itself (it held the old text's last
/// word) and words came after it, it ends with one.
fn replaced(gone: &[&Piece<'_>], came: &[&Piece<'_>], out: &mut Vec<Change>) {
    let mut deleted: String = gone.iter().map(|p| p.text.as_str()).collect();
    if !deleted.is_empty() {
        if out
            .last()
            .is_some_and(|c| !c.text.ends_with(char::is_whitespace))
        {
            deleted.insert(0, ' ');
        }
        if !came.is_empty() && !deleted.ends_with(char::is_whitespace) {
            deleted.push(' ');
        }
        push(out, ChangeKind::Deleted, &deleted);
    }
    for piece in came {
        push(out, ChangeKind::Inserted, &piece.text);
    }
}

/// The middles' changes: aligned by a longest common subsequence of words,
/// unless the table would have more than [`MAX_CELLS`] cells.
fn middle(old: &[Piece<'_>], new: &[Piece<'_>], out: &mut Vec<Change>) {
    if old.len().saturating_mul(new.len()) > MAX_CELLS {
        let (gone, came): (Vec<_>, Vec<_>) = (old.iter().collect(), new.iter().collect());
        replaced(&gone, &came, out);
        return;
    }
    let table = lcs_table(old, new, |a, b| a.word == b.word);
    let lcs = |row: usize, col: usize| {
        table
            .get(row)
            .and_then(|cells| cells.get(col))
            .copied()
            .unwrap_or(0)
    };
    let (mut gone, mut came) = (Vec::new(), Vec::new());
    let (mut row, mut col) = (0usize, 0usize);
    while let (Some(a), Some(b)) = (old.get(row), new.get(col)) {
        let (down, right) = (row.saturating_add(1), col.saturating_add(1));
        if a.word == b.word {
            replaced(&gone, &came, out);
            (gone, came) = (Vec::new(), Vec::new());
            push(out, ChangeKind::Same, &b.text);
            (row, col) = (down, right);
        } else if lcs(down, col) >= lcs(row, right) {
            gone.push(a);
            row = down;
        } else {
            came.push(b);
            col = right;
        }
    }
    gone.extend(old.get(row..).unwrap_or_default());
    came.extend(new.get(col..).unwrap_or_default());
    replaced(&gone, &came, out);
}

/// The word-level changes from `from` to `to`, in order: runs of kept,
/// deleted and inserted words, with no two neighbours of one kind. Kept
/// and inserted words carry `to`'s whitespace, deleted ones `from`'s; within
/// a changed stretch the deletion comes first. Two equal texts give one kept
/// run (none when both are blank).
#[must_use]
pub fn diff(from: &str, to: &str) -> Vec<Change> {
    let (old, new) = (pieces(from), pieces(to));
    let same = |(a, b): &(&Piece<'_>, &Piece<'_>)| a.word == b.word;
    let prefix = old.iter().zip(&new).take_while(same).count();
    let rest = old.len().min(new.len()).saturating_sub(prefix);
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(rest)
        .take_while(same)
        .count();
    let mut out = Vec::new();
    let (old_end, new_end) = (
        old.len().saturating_sub(suffix),
        new.len().saturating_sub(suffix),
    );
    for piece in new.get(..prefix).unwrap_or_default() {
        push(&mut out, ChangeKind::Same, &piece.text);
    }
    middle(
        old.get(prefix..old_end).unwrap_or_default(),
        new.get(prefix..new_end).unwrap_or_default(),
        &mut out,
    );
    for piece in new.get(new_end..).unwrap_or_default() {
        push(&mut out, ChangeKind::Same, &piece.text);
    }
    out
}
