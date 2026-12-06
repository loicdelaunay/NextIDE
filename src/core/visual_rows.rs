//! The editor's visual rows: which logical lines are shown, on how many rows each (soft word
//! wrap), and the bands above some lines (Code Vision). Every line ↔ y computation of the
//! editor goes through [`VisualRows`], so folding and wrapping are handled in one place.
//! Without wrapping nothing is stored per line: a 50 000-line file costs a few binary
//! searches a frame.

use super::carets::char_columns;
use std::ops::Range;
use std::sync::Arc;

/// Where the rows of a wrapped line start (char columns; the first is 0), and how many screen
/// columns the continuation rows are indented by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrapped {
    pub starts: Vec<usize>,
    pub indent: usize,
}

impl Wrapped {
    pub fn single() -> Self {
        Self { starts: vec![0], indent: 0 }
    }

    pub fn rows(&self) -> usize {
        self.starts.len()
    }

    /// The row a char column is on: a column at a break starts the next row.
    pub fn row_of(&self, column: usize) -> usize {
        self.starts.partition_point(|&s| s <= column).saturating_sub(1)
    }

    /// Char columns of row `row` of a line of `len` chars.
    pub fn row_range(&self, row: usize, len: usize) -> Range<usize> {
        let start = self.starts.get(row).copied().unwrap_or(len).min(len);
        let end = self.starts.get(row + 1).copied().unwrap_or(len).min(len);
        start..end
    }
}

/// Characters after which a line may break besides blanks.
fn breaks_after(c: char) -> bool {
    matches!(c, ',' | ';' | ')' | ']' | '}' | '>' | '-' | '/' | '|' | '&' | '?' | '!')
}

/// Characters before which a line may break.
fn breaks_before(c: char) -> bool {
    matches!(c, '(' | '[' | '{' | '.' | '<')
}

/// Wraps a line at `width` screen columns: breaks after blanks and punctuation when the row has
/// one, else at the column; blanks may hang past the edge. Continuation rows are indented like
/// the line's start (VS Code's "same" wrapping indent) unless that leaves too little room.
/// `hints` are (char column, screen columns) of the inlay hints drawn before those chars.
pub fn wrap_line(text: &str, hints: &[(usize, usize)], width: usize) -> Wrapped {
    let width = width.max(8);
    let chars: Vec<char> = text.chars().collect();
    let leading: usize = chars.iter().take_while(|c| **c == ' ' || **c == '\t').map(|c| char_columns(*c)).sum();
    let indent = if width.saturating_sub(leading) < (width / 3).max(10) { 0 } else { leading };
    let hint_at = |column: usize| -> usize { hints.iter().filter(|(c, _)| *c == column).map(|(_, w)| *w).sum() };
    let mut starts = vec![0];
    let mut x = 0usize;
    // Where the current row may break (char column of the next row's start), if anywhere.
    let mut opportunity: Option<usize> = None;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        let row_start = *starts.last().expect("never empty");
        let w = char_columns(c) + hint_at(index);
        let blank = c == ' ' || c == '\t';
        if index > row_start && breaks_before(c) && !chars[index - 1].is_whitespace() {
            opportunity = Some(index);
        }
        if x + w > width && index > row_start && !blank {
            let at = opportunity.filter(|&o| o > row_start && o <= index).unwrap_or(index);
            starts.push(at);
            opportunity = None;
            // The row restarts at `at`: its width so far.
            x = indent + (at..index).map(|i| char_columns(chars[i]) + hint_at(i)).sum::<usize>();
            continue;
        }
        x += w;
        // Not before closing punctuation: `;` or `)` never starts a row when it can be helped.
        let closing_next = chars.get(index + 1).is_some_and(|n| matches!(n, ';' | ',' | ')' | ']' | '}' | '.'));
        if blank || (breaks_after(c) && !closing_next) {
            opportunity = Some(index + 1);
        }
        index += 1;
    }
    // A hint at the very end of the line stays on the last row.
    Wrapped { starts, indent }
}

/// Rows of each line when wrapping, as prefix sums: `prefix[l]` rows before line `l`
/// (folds not counted here).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WrapIndex {
    prefix: Vec<u32>,
}

impl WrapIndex {
    pub fn from_rows(rows: &[u32]) -> Self {
        let mut prefix = Vec::with_capacity(rows.len() + 1);
        let mut total = 0u32;
        prefix.push(0);
        for r in rows {
            total += (*r).max(1);
            prefix.push(total);
        }
        Self { prefix }
    }
}

/// Logical lines ↔ visual rows for one frame of the editor.
#[derive(Debug, Clone, PartialEq)]
pub struct VisualRows {
    line_count: usize,
    /// Hidden lines (folded regions), sorted, disjoint, not touching.
    hidden: Vec<Range<usize>>,
    /// Raw rows hidden by the ranges before each one (and in all of them, last).
    hidden_rows: Vec<usize>,
    /// Visible lines with a band above them, sorted.
    bands: Vec<usize>,
    wrap: Option<Arc<WrapIndex>>,
}

impl VisualRows {
    /// `folded`: (header line, last hidden line) of each folded region (they may nest);
    /// `bands`: lines with a band above; `wrap`: rows per line when wrapping.
    pub fn new(line_count: usize, folded: &[(usize, usize)], bands: &[usize], wrap: Option<Arc<WrapIndex>>) -> Self {
        let line_count = line_count.max(1);
        let mut ranges: Vec<Range<usize>> = folded.iter().filter(|(a, b)| b > a && *a < line_count).map(|&(a, b)| a + 1..(b + 1).min(line_count)).filter(|r| !r.is_empty()).collect();
        ranges.sort_by_key(|r| r.start);
        let mut hidden: Vec<Range<usize>> = Vec::new();
        for range in ranges {
            match hidden.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => hidden.push(range),
            }
        }
        let wrap = wrap.filter(|w| w.prefix.len() == line_count + 1);
        let mut rows = Self { line_count, hidden, hidden_rows: Vec::new(), bands: Vec::new(), wrap };
        let mut total = 0;
        rows.hidden_rows.push(0);
        for range in rows.hidden.clone() {
            total += rows.raw_before(range.end) - rows.raw_before(range.start);
            rows.hidden_rows.push(total);
        }
        let mut bands: Vec<usize> = bands.iter().copied().filter(|&l| l < line_count && !rows.is_hidden(l)).collect();
        bands.sort_unstable();
        bands.dedup();
        rows.bands = bands;
        rows
    }

    /// One row per line, nothing folded (for documents shown without the editor's layout).
    pub fn plain(line_count: usize) -> Self {
        Self::new(line_count, &[], &[], None)
    }

    pub fn line_count(&self) -> usize {
        self.line_count
    }

    pub fn wraps(&self) -> bool {
        self.wrap.is_some()
    }

    pub fn has_hidden(&self) -> bool {
        !self.hidden.is_empty()
    }

    fn raw_before(&self, line: usize) -> usize {
        match &self.wrap {
            Some(w) => w.prefix[line.min(self.line_count)] as usize,
            None => line.min(self.line_count),
        }
    }

    /// The hidden range holding `line`, if any.
    pub fn hidden_range(&self, line: usize) -> Option<Range<usize>> {
        let k = self.hidden.partition_point(|r| r.end <= line);
        self.hidden.get(k).filter(|r| r.start <= line).cloned()
    }

    pub fn is_hidden(&self, line: usize) -> bool {
        self.hidden_range(line).is_some()
    }

    /// The visible line that shows `line`: itself, or the header of the fold hiding it.
    pub fn shown_line(&self, line: usize) -> usize {
        match self.hidden_range(line.min(self.line_count - 1)) {
            Some(range) => range.start.saturating_sub(1),
            None => line.min(self.line_count - 1),
        }
    }

    /// Rows `line` takes on screen (0 when hidden).
    pub fn rows(&self, line: usize) -> usize {
        if line >= self.line_count || self.is_hidden(line) {
            return 0;
        }
        self.raw_before(line + 1) - self.raw_before(line)
    }

    /// Visible rows before `line` (a hidden line counts as the line after its fold).
    pub fn rows_before(&self, line: usize) -> usize {
        let line = line.min(self.line_count);
        let k = self.hidden.partition_point(|r| r.end <= line);
        match self.hidden.get(k).filter(|r| r.start <= line) {
            Some(range) => self.raw_before(range.end) - self.hidden_rows[k + 1],
            None => self.raw_before(line) - self.hidden_rows[k],
        }
    }

    pub fn total_rows(&self) -> usize {
        self.rows_before(self.line_count)
    }

    /// Bands above lines up to `line` included.
    pub fn bands_through(&self, line: usize) -> usize {
        self.bands.partition_point(|&l| l <= line)
    }

    pub fn has_band(&self, line: usize) -> bool {
        self.bands.binary_search(&line).is_ok()
    }

    /// Top of the first row of `line`, below its band.
    pub fn y_of(&self, line: usize, row_height: f32, band_height: f32) -> f32 {
        self.rows_before(line) as f32 * row_height + self.bands_through(line) as f32 * band_height
    }

    pub fn total_height(&self, row_height: f32, band_height: f32) -> f32 {
        self.total_rows() as f32 * row_height + self.bands.len() as f32 * band_height
    }

    /// The visible line and its row at `y` (a band belongs to the line under it).
    pub fn line_at_y(&self, y: f32, row_height: f32, band_height: f32) -> (usize, usize) {
        let band = |l: usize| if self.has_band(l) { band_height } else { 0.0 };
        let (mut low, mut high) = (0usize, self.line_count);
        while low + 1 < high {
            let middle = (low + high) / 2;
            if self.y_of(middle, row_height, band_height) - band(middle) <= y {
                low = middle;
            } else {
                high = middle;
            }
        }
        let line = self.shown_line(low);
        let row = ((y - self.y_of(line, row_height, band_height)) / row_height).floor().max(0.0) as usize;
        (line, row.min(self.rows(line).max(1) - 1))
    }

    /// The visible line and its row of visual row `row` (counted from the top).
    pub fn line_of_row(&self, row: usize) -> (usize, usize) {
        let (mut low, mut high) = (0usize, self.line_count);
        while low + 1 < high {
            let middle = (low + high) / 2;
            if self.rows_before(middle) <= row {
                low = middle;
            } else {
                high = middle;
            }
        }
        let line = self.shown_line(low);
        (line, row.saturating_sub(self.rows_before(line)).min(self.rows(line).max(1) - 1))
    }

    /// The visible lines of `first..=last`, jumping over folded ranges.
    pub fn visible_lines(&self, first: usize, last: usize) -> Vec<usize> {
        let last = last.min(self.line_count - 1);
        let mut lines = Vec::new();
        let mut line = first;
        while line <= last {
            match self.hidden_range(line) {
                Some(range) => line = range.end,
                None => {
                    lines.push(line);
                    line += 1;
                }
            }
        }
        lines
    }

    /// The hidden ranges intersecting `lines`.
    pub fn hidden_in(&self, lines: Range<usize>) -> &[Range<usize>] {
        let from = self.hidden.partition_point(|r| r.end <= lines.start);
        let to = self.hidden.partition_point(|r| r.start < lines.end);
        &self.hidden[from..to.max(from)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows_of(text: &str, width: usize) -> Vec<String> {
        let wrapped = wrap_line(text, &[], width);
        let chars: Vec<char> = text.chars().collect();
        (0..wrapped.rows()).map(|r| chars[wrapped.row_range(r, chars.len())].iter().collect()).collect()
    }

    #[test]
    fn lines_wrap_at_blanks_and_punctuation_else_at_the_column() {
        assert_eq!(rows_of("the quick brown fox jumps", 10), ["the quick ", "brown fox ", "jumps"]);
        // A word longer than the row is cut at the column.
        assert_eq!(rows_of("abcdefghijklmnopqrstuvwxyz", 10), ["abcdefghij", "klmnopqrst", "uvwxyz"]);
        // Code breaks before a member access or after a comma.
        assert_eq!(rows_of("names.Where(n).Select(m)", 14), ["names.Where(n)", ".Select(m)"]);
        assert_eq!(rows_of("call(alpha, beta, gamma)", 12), ["call(alpha, ", "beta, gamma)"]);
        assert_eq!(rows_of("call(a, b);", 10), ["call(a, ", "b);"], "a row does not start with `;`");
        // Continuation rows keep the line's indentation; a short line is one row.
        let wrapped = wrap_line("        let total = first + second + third;", &[], 30);
        assert_eq!(wrapped.indent, 8);
        assert_eq!(wrapped.starts, vec![0, 28]);
        assert_eq!(wrap_line("short", &[], 40), Wrapped::single());
        // An inlay hint takes room in the row it is drawn in.
        assert_eq!(wrap_line("abc def", &[(4, 6)], 9).starts, vec![0, 4]);
        let w = wrap_line("aaaa bbbb cccc", &[], 8);
        assert_eq!((w.row_of(0), w.row_of(4), w.row_of(5), w.row_of(14)), (0, 0, 1, 2));
    }

    #[test]
    fn folded_lines_take_no_rows() {
        // Lines 2..=4 folded under line 1, line 7 under line 6 (and a nested fold inside the first).
        let rows = VisualRows::new(10, &[(1, 4), (2, 3), (6, 7)], &[], None);
        assert_eq!(rows.total_rows(), 6);
        assert_eq!((rows.rows_before(1), rows.rows_before(5), rows.rows_before(8)), (1, 2, 4));
        assert!(rows.is_hidden(3) && !rows.is_hidden(5) && rows.rows(4) == 0);
        assert_eq!(rows.shown_line(3), 1);
        assert_eq!(rows.line_of_row(2), (5, 0));
        assert_eq!(rows.line_of_row(4), (8, 0));
        assert_eq!(rows.line_at_y(2.5 * 20.0, 20.0, 15.0), (5, 0));
        assert_eq!(rows.hidden_in(0..10).len(), 2);
    }

    #[test]
    fn wrapped_rows_folds_and_bands_round_trip() {
        // Rows per line: 1, 3, 1, 2, 1; lines 2..=3 folded under line 1; a band above line 4.
        let wrap = Arc::new(WrapIndex::from_rows(&[1, 3, 1, 2, 1]));
        let rows = VisualRows::new(5, &[(1, 3)], &[4, 2], Some(wrap));
        assert_eq!(rows.total_rows(), 5, "1 + 3 + 1: lines 2 and 3 are hidden");
        assert_eq!((rows.rows(1), rows.rows(3)), (3, 0));
        assert!(!rows.has_band(2), "a band above a hidden line is dropped");
        let (rh, bh) = (20.0, 10.0);
        assert_eq!(rows.y_of(4, rh, bh), 4.0 * rh + bh);
        assert_eq!(rows.total_height(rh, bh), 5.0 * rh + bh);
        // Every visible row maps back to its line and row.
        for row in 0..rows.total_rows() {
            let (line, k) = rows.line_of_row(row);
            assert_eq!(rows.rows_before(line) + k, row);
            let y = rows.y_of(line, rh, bh) + k as f32 * rh + 1.0;
            assert_eq!(rows.line_at_y(y, rh, bh), (line, k));
        }
        // The band above line 4 belongs to line 4.
        assert_eq!(rows.line_at_y(4.0 * rh + 2.0, rh, bh), (4, 0));
    }
}
