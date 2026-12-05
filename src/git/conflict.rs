//! Parsing of conflict markers for the merge tool.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Common(Vec<String>),
    Conflict { ours: Vec<String>, base: Vec<String>, theirs: Vec<String>, ours_label: String, theirs_label: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Choice {
    #[default]
    Unresolved,
    Ours,
    Theirs,
    OursThenTheirs,
    TheirsThenOurs,
    Base,
}

pub fn parse(text: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut common = Vec::new();
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let l = line.trim_end_matches(['\n', '\r']);
        if l.starts_with("<<<<<<<") {
            if !common.is_empty() {
                out.push(Segment::Common(std::mem::take(&mut common)));
            }
            let ours_label = l.trim_start_matches('<').trim().to_string();
            let mut ours = Vec::new();
            let mut base = Vec::new();
            let mut theirs = Vec::new();
            let mut theirs_label = String::new();
            let mut stage = 0; // 0 ours, 1 base, 2 theirs
            for line in lines.by_ref() {
                let t = line.trim_end_matches(['\n', '\r']);
                if t.starts_with("|||||||") && stage == 0 {
                    stage = 1;
                } else if t.starts_with("=======") && stage < 2 {
                    stage = 2;
                } else if t.starts_with(">>>>>>>") && stage == 2 {
                    theirs_label = t.trim_start_matches('>').trim().to_string();
                    break;
                } else {
                    match stage {
                        0 => ours.push(line.to_string()),
                        1 => base.push(line.to_string()),
                        _ => theirs.push(line.to_string()),
                    }
                }
            }
            out.push(Segment::Conflict { ours, base, theirs, ours_label, theirs_label });
        } else {
            common.push(line.to_string());
        }
    }
    if !common.is_empty() {
        out.push(Segment::Common(common));
    }
    out
}

pub fn has_markers(text: &str) -> bool {
    text.lines().any(|l| l.starts_with("<<<<<<<")) && text.lines().any(|l| l.starts_with(">>>>>>>"))
}

/// Builds the output text from the segments and per-conflict choices.
pub fn render(segments: &[Segment], choices: &[Choice]) -> String {
    let mut out = String::new();
    let mut ci = 0;
    for s in segments {
        match s {
            Segment::Common(lines) => lines.iter().for_each(|l| out.push_str(l)),
            Segment::Conflict { ours, base, theirs, ours_label, theirs_label } => {
                let c = choices.get(ci).copied().unwrap_or_default();
                ci += 1;
                let push = |out: &mut String, v: &Vec<String>| v.iter().for_each(|l| out.push_str(l));
                match c {
                    Choice::Ours => push(&mut out, ours),
                    Choice::Theirs => push(&mut out, theirs),
                    Choice::Base => push(&mut out, base),
                    Choice::OursThenTheirs => {
                        push(&mut out, ours);
                        push(&mut out, theirs);
                    }
                    Choice::TheirsThenOurs => {
                        push(&mut out, theirs);
                        push(&mut out, ours);
                    }
                    Choice::Unresolved => {
                        out.push_str(&format!("<<<<<<< {ours_label}\n"));
                        push(&mut out, ours);
                        out.push_str("=======\n");
                        push(&mut out, theirs);
                        out.push_str(&format!(">>>>>>> {theirs_label}\n"));
                    }
                }
            }
        }
    }
    out
}

/// Builds segments from the three sides when the working file has no markers
/// (computed with a line based 3-way merge).
pub fn from_sides(base: &str, ours: &str, theirs: &str) -> Vec<Segment> {
    use similar::{capture_diff_slices, Algorithm, DiffOp};
    let b: Vec<&str> = base.split_inclusive('\n').collect();
    let o: Vec<&str> = ours.split_inclusive('\n').collect();
    let t: Vec<&str> = theirs.split_inclusive('\n').collect();
    // map base line -> matched index in ours/theirs
    let map = |other: &[&str]| -> Vec<Option<usize>> {
        let mut m = vec![None; b.len()];
        for op in capture_diff_slices(Algorithm::Myers, &b, other) {
            if let DiffOp::Equal { old_index, new_index, len } = op {
                for k in 0..len {
                    m[old_index + k] = Some(new_index + k);
                }
            }
        }
        m
    };
    let mo = map(&o);
    let mt = map(&t);
    let mut out: Vec<Segment> = Vec::new();
    let (mut bi, mut oi, mut ti) = (0usize, 0usize, 0usize);
    let push_common = |out: &mut Vec<Segment>, l: &str| match out.last_mut() {
        Some(Segment::Common(v)) => v.push(l.to_string()),
        _ => out.push(Segment::Common(vec![l.to_string()])),
    };
    loop {
        // stable line: base line matched in both at the current positions
        if bi < b.len() && mo[bi] == Some(oi) && mt[bi] == Some(ti) {
            push_common(&mut out, b[bi]);
            bi += 1;
            oi += 1;
            ti += 1;
            continue;
        }
        if bi >= b.len() && oi >= o.len() && ti >= t.len() {
            break;
        }
        // find next sync point
        let mut nb = bi;
        while nb < b.len() && !(mo[nb].map(|x| x >= oi).unwrap_or(false) && mt[nb].map(|x| x >= ti).unwrap_or(false)) {
            nb += 1;
        }
        let (no, nt) = if nb < b.len() { (mo[nb].unwrap(), mt[nb].unwrap()) } else { (o.len(), t.len()) };
        let base_chunk: Vec<String> = b[bi..nb].iter().map(|s| s.to_string()).collect();
        let ours_chunk: Vec<String> = o[oi..no].iter().map(|s| s.to_string()).collect();
        let theirs_chunk: Vec<String> = t[ti..nt].iter().map(|s| s.to_string()).collect();
        if ours_chunk == base_chunk {
            theirs_chunk.iter().for_each(|l| push_common(&mut out, l));
        } else if theirs_chunk == base_chunk || ours_chunk == theirs_chunk {
            ours_chunk.iter().for_each(|l| push_common(&mut out, l));
        } else {
            out.push(Segment::Conflict {
                ours: ours_chunk,
                base: base_chunk,
                theirs: theirs_chunk,
                ours_label: "ours".into(),
                theirs_label: "theirs".into(),
            });
        }
        bi = nb;
        oi = no;
        ti = nt;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_and_render() {
        let t = "a\n<<<<<<< HEAD\nb\n=======\nc\n>>>>>>> feat\nd\n";
        let s = parse(t);
        assert_eq!(s.len(), 3);
        assert_eq!(render(&s, &[Choice::Theirs]), "a\nc\nd\n");
        assert_eq!(render(&s, &[Choice::Unresolved]), t);
    }
    #[test]
    fn three_way() {
        let s = from_sides("a\nb\nc\nd\ne\n", "a\nB\nc\nd\ne\n", "a\nb\nc\nd\nE\n");
        assert_eq!(render(&s, &[]), "a\nB\nc\nd\nE\n");
        let s = from_sides("a\nb\nc\n", "a\nX\nc\n", "a\nY\nc\n");
        assert!(s.iter().any(|x| matches!(x, Segment::Conflict { .. })));
    }
}
