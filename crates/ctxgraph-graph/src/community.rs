//! Parts of a project: groups of files that use each other more than the
//! rest (design 5.13).

use std::collections::BTreeMap;
use std::path::PathBuf;

use ctxgraph_core::graph::FileLinks;
use ctxgraph_core::traits::CommunityDetector;

/// A move must gain at least this share of the total weight, so rounding
/// cannot move a file back and forth.
const MIN_GAIN: f64 = 1e-12;

/// The Louvain method, visiting files in their order and without
/// randomness: the same links always give the same groups.
#[derive(Debug, Clone)]
pub struct Louvain {
    resolution: f64,
}

impl Louvain {
    pub const NAME: &'static str = "louvain";
    pub const DEFAULT_RESOLUTION: f64 = 1.0;

    /// A higher `resolution` gives more and smaller groups.
    pub fn new(resolution: f64) -> Self {
        Self { resolution }
    }
}

impl Default for Louvain {
    fn default() -> Self {
        Self::new(Self::DEFAULT_RESOLUTION)
    }
}

impl CommunityDetector for Louvain {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn detect(&self, links: &FileLinks) -> Vec<Vec<usize>> {
        let mut groups: Vec<Vec<usize>> = (0..links.files.len()).map(|file| vec![file]).collect();
        let mut level = Level::of_files(links);
        while let Some(assignment) = level.move_members(self.resolution) {
            let count = assignment.iter().max().map_or(0, |last| last + 1);
            let mut merged = vec![Vec::new(); count];
            for (members, &group) in groups.iter_mut().zip(&assignment) {
                merged[group].append(members);
            }
            groups = merged;
            level = level.merge(&assignment, count);
        }
        for group in &mut groups {
            group.sort_unstable();
        }
        groups
    }
}

/// An undirected weighted graph whose members are files or, after a merge,
/// groups of files.
struct Level {
    neighbors: Vec<Vec<(usize, f64)>>,
    /// Weight of all link ends of a member, those inside it included.
    degrees: Vec<f64>,
}

impl Level {
    fn of_files(links: &FileLinks) -> Self {
        let mut weights: Vec<(usize, usize, f64)> = links
            .links
            .iter()
            .filter(|link| link.from != link.to)
            .map(|link| (link.from.min(link.to), link.from.max(link.to), link.weight))
            .collect();
        // Sums of floats depend on the order of their terms.
        weights.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)).then(a.2.total_cmp(&b.2)));
        let mut pairs: BTreeMap<(usize, usize), f64> = BTreeMap::new();
        for (a, b, weight) in weights {
            *pairs.entry((a, b)).or_default() += weight;
        }
        let mut neighbors = vec![Vec::new(); links.files.len()];
        for ((a, b), weight) in pairs {
            neighbors[a].push((b, weight));
            neighbors[b].push((a, weight));
        }
        let degrees = neighbors
            .iter()
            .map(|all| all.iter().map(|(_, weight)| weight).sum())
            .collect();
        Self { neighbors, degrees }
    }

    /// Moves members between groups while that raises the modularity.
    /// Returns each member's group, numbered without gaps, or `None` when
    /// every member stays alone.
    fn move_members(&self, resolution: f64) -> Option<Vec<usize>> {
        let total: f64 = self.degrees.iter().sum();
        let mut group: Vec<usize> = (0..self.neighbors.len()).collect();
        let mut group_degrees = self.degrees.clone();
        let mut moved_ever = false;
        loop {
            let mut moved = false;
            for member in 0..self.neighbors.len() {
                let degree = self.degrees[member];
                let own = group[member];
                group_degrees[own] -= degree;
                let mut shared: BTreeMap<usize, f64> = BTreeMap::new();
                for &(neighbor, weight) in &self.neighbors[member] {
                    *shared.entry(group[neighbor]).or_default() += weight;
                }
                let gain = |target: usize, weight: f64| {
                    weight - resolution * degree * group_degrees[target] / total
                };
                let mut best = own;
                let mut best_gain = gain(own, shared.get(&own).copied().unwrap_or(0.0));
                for (&target, &weight) in &shared {
                    let candidate = gain(target, weight);
                    if candidate > best_gain + MIN_GAIN * total {
                        best = target;
                        best_gain = candidate;
                    }
                }
                group_degrees[best] += degree;
                if best != own {
                    group[member] = best;
                    moved = true;
                }
            }
            if !moved {
                break;
            }
            moved_ever = true;
        }
        moved_ever.then(|| number_without_gaps(&group))
    }

    /// The graph whose members are the groups of `assignment`.
    fn merge(&self, assignment: &[usize], count: usize) -> Self {
        let mut weights: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); count];
        let mut degrees = vec![0.0; count];
        for (member, neighbors) in self.neighbors.iter().enumerate() {
            let group = assignment[member];
            degrees[group] += self.degrees[member];
            for &(neighbor, weight) in neighbors {
                if assignment[neighbor] != group {
                    *weights[group].entry(assignment[neighbor]).or_default() += weight;
                }
            }
        }
        Self {
            neighbors: weights
                .into_iter()
                .map(|all| all.into_iter().collect())
                .collect(),
            degrees,
        }
    }
}

fn number_without_gaps(group: &[usize]) -> Vec<usize> {
    let mut numbers: BTreeMap<usize, usize> = BTreeMap::new();
    group
        .iter()
        .map(|old| {
            let next = numbers.len();
            *numbers.entry(*old).or_insert(next)
        })
        .collect()
}

/// A group of files that use each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// The file with the closest ties to the others first.
    pub files: Vec<PathBuf>,
    /// Other parts this one uses, as indexes, the most used first.
    pub uses: Vec<usize>,
}

/// Every file of `links` in exactly one part, the largest part first.
pub fn parts(links: &FileLinks, detector: &dyn CommunityDetector) -> Vec<Part> {
    let mut groups = detector.detect(links);
    for group in &mut groups {
        group.sort_unstable();
    }
    groups.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

    let mut part_of = vec![0; links.files.len()];
    for (part, group) in groups.iter().enumerate() {
        for &file in group {
            part_of[file] = part;
        }
    }
    let mut ties = vec![0.0; links.files.len()];
    let mut uses: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); groups.len()];
    for link in &links.links {
        let (from, to) = (part_of[link.from], part_of[link.to]);
        if from == to {
            ties[link.from] += link.weight;
            ties[link.to] += link.weight;
        } else {
            *uses[from].entry(to).or_default() += link.weight;
        }
    }
    groups
        .into_iter()
        .zip(uses)
        .map(|(mut group, uses)| {
            group.sort_by(|&a, &b| ties[b].total_cmp(&ties[a]).then(a.cmp(&b)));
            let mut uses: Vec<(usize, f64)> = uses.into_iter().collect();
            uses.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            Part {
                files: group.iter().map(|&f| links.files[f].clone()).collect(),
                uses: uses.into_iter().map(|(part, _)| part).collect(),
            }
        })
        .collect()
}
