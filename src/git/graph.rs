//! Commit loading and lane layout for the commit graph.
//!
//! The layout is a single O(n * lanes) pass over commits in topological
//! order. For every row we store the edges that connect the previous row's
//! centre with this row's centre so the renderer can draw only visible rows.

use super::model::*;
use anyhow::Result;
use git2::{Oid, Repository, Sort};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
pub struct GraphOptions {
    pub max_commits: usize,
    pub include_remote: bool,
    pub include_tags: bool,
    pub include_stashes: bool,
    pub hidden_refs: HashSet<String>,
    pub solo_refs: HashSet<String>,
}

impl Default for GraphOptions {
    fn default() -> Self {
        Self {
            max_commits: 20_000,
            include_remote: true,
            include_tags: true,
            include_stashes: true,
            hidden_refs: HashSet::new(),
            solo_refs: HashSet::new(),
        }
    }
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

pub fn load_graph(repo: &Repository, info: &RepoInfo, opts: &GraphOptions) -> Result<Graph> {
    let mut walk = repo.revwalk()?;
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)?;

    let solo = !opts.solo_refs.is_empty();
    let wanted = |full: &str| -> bool {
        if solo {
            opts.solo_refs.contains(full)
        } else {
            !opts.hidden_refs.contains(full)
        }
    };

    let mut pushed = 0usize;
    if let Some(h) = info.head_oid {
        if !solo || info.local.iter().any(|b| b.is_head && opts.solo_refs.contains(&b.full_name)) || info.detached {
            if walk.push(h).is_ok() {
                pushed += 1;
            }
        }
    }
    for b in &info.local {
        if let Some(o) = b.oid {
            if wanted(&b.full_name) && walk.push(o).is_ok() {
                pushed += 1;
            }
        }
    }
    if opts.include_remote {
        for b in &info.remote_branches {
            if let Some(o) = b.oid {
                if wanted(&b.full_name) && walk.push(o).is_ok() {
                    pushed += 1;
                }
            }
        }
    }
    if opts.include_tags && !solo {
        for t in &info.tags {
            if repo.find_commit(t.target).is_ok() {
                let _ = walk.push(t.target);
            }
        }
    }

    let mut commits: Vec<CommitNode> = Vec::with_capacity(opts.max_commits.min(100_000));
    let mut truncated = false;
    if pushed > 0 || !info.tags.is_empty() {
        for oid in walk {
            let oid = match oid {
                Ok(o) => o,
                Err(_) => continue,
            };
            if commits.len() >= opts.max_commits {
                truncated = true;
                break;
            }
            let c = match repo.find_commit(oid) {
                Ok(c) => c,
                Err(_) => continue,
            };
            let author = c.author();
            commits.push(CommitNode {
                oid,
                parents: c.parent_ids().collect(),
                summary: c.summary_bytes().map(lossy).unwrap_or_default(),
                author: author.name_bytes().pipe(lossy),
                email: author.email_bytes().pipe(lossy),
                time: author.when().seconds(),
                offset_min: author.when().offset_minutes(),
            });
        }
    }

    // Stashes: insert just above their base commit, showing only the first parent.
    let mut stash_oids = HashSet::new();
    if opts.include_stashes && !info.stashes.is_empty() {
        let mut inserts: Vec<(usize, CommitNode)> = Vec::new();
        let pos: HashMap<Oid, usize> = commits.iter().enumerate().map(|(i, c)| (c.oid, i)).collect();
        for s in &info.stashes {
            if let Ok(c) = repo.find_commit(s.oid) {
                let base = c.parent_id(0).ok();
                if let Some(p) = base.and_then(|b| pos.get(&b).copied()) {
                    let author = c.author();
                    stash_oids.insert(s.oid);
                    inserts.push((
                        p,
                        CommitNode {
                            oid: s.oid,
                            parents: vec![base.unwrap()],
                            summary: s.message.clone(),
                            author: author.name_bytes().pipe(lossy),
                            email: author.email_bytes().pipe(lossy),
                            time: author.when().seconds(),
                            offset_min: author.when().offset_minutes(),
                        },
                    ));
                }
            }
        }
        if !inserts.is_empty() {
            inserts.sort_by_key(|(p, _)| *p);
            let mut out = Vec::with_capacity(commits.len() + inserts.len());
            let mut it = inserts.into_iter().peekable();
            for (i, c) in commits.into_iter().enumerate() {
                while let Some((p, _)) = it.peek() {
                    if *p == i {
                        out.push(it.next().unwrap().1);
                    } else {
                        break;
                    }
                }
                out.push(c);
            }
            commits = out;
        }
    }

    let mut g = layout(commits, truncated);
    g.refs = super::repo::collect_refs(repo, info, opts.include_remote, opts.include_tags);
    if opts.include_stashes {
        for s in &info.stashes {
            if stash_oids.contains(&s.oid) {
                g.refs.entry(s.oid).or_default().push(RefLabel {
                    name: format!("stash@{{{}}}", s.index),
                    full: format!("stash@{{{}}}", s.index),
                    kind: RefKind::Stash,
                    is_head: false,
                });
            }
        }
    }
    g.stash_oids = stash_oids;
    Ok(g)
}

trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}
impl<T> Pipe for T {}

struct Slot {
    oid: Oid,
    sources: Vec<u16>,
}

pub fn layout(commits: Vec<CommitNode>, truncated: bool) -> Graph {
    let index: HashMap<Oid, usize> = commits.iter().enumerate().map(|(i, c)| (c.oid, i)).collect();
    let mut lanes: Vec<Option<Slot>> = Vec::new();
    let mut rows = Vec::with_capacity(commits.len());
    let mut edges: Vec<Edge> = Vec::with_capacity(commits.len() * 3);
    let mut max_lanes = 0usize;

    for c in commits.iter() {
        let node_lane = match lanes.iter().position(|l| matches!(l, Some(s) if s.oid == c.oid)) {
            Some(l) => l,
            None => match lanes.iter().position(|l| l.is_none()) {
                Some(free) => free,
                None => {
                    lanes.push(None);
                    lanes.len() - 1
                }
            },
        };

        let edge_start = edges.len() as u32;
        for (l, slot) in lanes.iter().enumerate() {
            if let Some(s) = slot {
                let to = if s.oid == c.oid { node_lane } else { l };
                for &src in &s.sources {
                    edges.push(Edge { from: src, to: to as u16, color: l as u16 });
                }
            }
        }
        let edge_end = edges.len() as u32;

        // Lanes that pointed at this commit end here; others pass through.
        for (l, slot) in lanes.iter_mut().enumerate() {
            match slot {
                Some(s) if s.oid == c.oid => *slot = None,
                Some(s) => {
                    s.sources.clear();
                    s.sources.push(l as u16);
                }
                None => {}
            }
        }

        // Parents that exist in the graph (or any parent when the graph is truncated).
        let mut parents = c.parents.iter().filter(|p| truncated || index.contains_key(p));
        if let Some(&p0) = parents.next() {
            if node_lane >= lanes.len() {
                lanes.resize_with(node_lane + 1, || None);
            }
            lanes[node_lane] = Some(Slot { oid: p0, sources: vec![node_lane as u16] });
        }
        for &p in parents {
            if let Some(l) = lanes.iter().position(|l| matches!(l, Some(s) if s.oid == p)) {
                if let Some(s) = lanes[l].as_mut() {
                    s.sources.push(node_lane as u16);
                }
            } else {
                let free = lanes
                    .iter()
                    .enumerate()
                    .skip(node_lane + 1)
                    .find(|(_, l)| l.is_none())
                    .map(|(i, _)| i);
                let f = match free {
                    Some(f) => f,
                    None => {
                        lanes.push(None);
                        lanes.len() - 1
                    }
                };
                lanes[f] = Some(Slot { oid: p, sources: vec![node_lane as u16] });
            }
        }
        while matches!(lanes.last(), Some(None)) {
            lanes.pop();
        }
        let width = lanes.len().max(node_lane + 1);
        max_lanes = max_lanes.max(width);
        rows.push(GraphRow { lane: node_lane as u16, edge_start, edge_end, width: width as u16 });
    }

    // trailing edges below the last row (for truncated graphs)
    Graph {
        commits,
        rows,
        edges,
        max_lanes: max_lanes.max(1),
        index,
        refs: HashMap::new(),
        truncated,
        stash_oids: HashSet::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u8) -> Oid {
        Oid::from_bytes(&[n; 20]).unwrap()
    }
    fn node(n: u8, parents: &[u8]) -> CommitNode {
        CommitNode {
            oid: oid(n),
            parents: parents.iter().map(|p| oid(*p)).collect(),
            summary: String::new(),
            author: String::new(),
            email: String::new(),
            time: 0,
            offset_min: 0,
        }
    }

    #[test]
    fn linear_history_uses_one_lane() {
        let g = layout(vec![node(3, &[2]), node(2, &[1]), node(1, &[])], false);
        assert_eq!(g.max_lanes, 1);
        assert!(g.rows.iter().all(|r| r.lane == 0));
    }

    #[test]
    fn merge_creates_second_lane_and_converges() {
        // 4 = merge(3, 2); 3 -> 1; 2 -> 1
        let g = layout(vec![node(4, &[3, 2]), node(3, &[1]), node(2, &[1]), node(1, &[])], false);
        assert_eq!(g.max_lanes, 2);
        assert_eq!(g.rows[0].lane, 0);
        assert_eq!(g.rows[2].lane, 1);
        assert_eq!(g.rows[3].lane, 0);
        // row 3 must have an edge converging from lane 1 to lane 0
        assert!(g.edges_of(3).iter().any(|e| e.from == 1 && e.to == 0));
    }
}
