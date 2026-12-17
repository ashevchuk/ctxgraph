//! Parts of a project found by Louvain.

use std::path::PathBuf;

use ctxgraph_core::graph::{FileLink, FileLinks};
use ctxgraph_core::traits::CommunityDetector;
use ctxgraph_graph::community::{Louvain, parts};
use proptest::prelude::*;

fn links(files: &[&str], uses: &[(&str, &str, f64)]) -> FileLinks {
    let position = |name: &str| files.iter().position(|f| *f == name).unwrap();
    FileLinks {
        files: files.iter().map(PathBuf::from).collect(),
        links: uses
            .iter()
            .map(|(from, to, weight)| FileLink {
                from: position(from),
                to: position(to),
                weight: *weight,
            })
            .collect(),
    }
}

/// Two triangles whose files all use one helper a little, and a file
/// nothing uses.
fn two_clusters() -> FileLinks {
    links(
        &["a1", "a2", "a3", "alone", "b1", "b2", "b3", "util"],
        &[
            ("a1", "a2", 1.0),
            ("a1", "a3", 2.0),
            ("a2", "a3", 1.0),
            ("b1", "b2", 1.0),
            ("b2", "b3", 2.0),
            ("b3", "b1", 1.0),
            ("a1", "util", 0.3),
            ("a2", "util", 0.3),
            ("b1", "util", 0.2),
            ("b2", "util", 0.2),
        ],
    )
}

#[test]
fn a_shared_helper_does_not_join_two_clusters() {
    let parts = parts(&two_clusters(), &Louvain::default());
    let files: Vec<Vec<&str>> = parts
        .iter()
        .map(|p| p.files.iter().map(|f| f.to_str().unwrap()).collect())
        .collect();
    assert_eq!(
        files,
        [
            vec!["a1", "a3", "a2", "util"],
            vec!["b2", "b3", "b1"],
            vec!["alone"]
        ]
    );
    assert_eq!(parts[0].uses, Vec::<usize>::new());
    assert_eq!(parts[1].uses, [0]);
}

#[test]
fn a_higher_resolution_gives_smaller_groups() {
    let groups = |resolution| Louvain::new(resolution).detect(&two_clusters()).len();
    assert_eq!(groups(0.01), 2);
    assert_eq!(groups(1.0), 3);
    assert_eq!(groups(50.0), 8);
}

#[test]
fn files_without_links_stay_alone() {
    let nothing: [Vec<usize>; 0] = [];
    assert_eq!(Louvain::default().detect(&FileLinks::default()), nothing);
    let unlinked = links(&["a", "b"], &[]);
    assert_eq!(Louvain::default().detect(&unlinked), [vec![0], vec![1]]);
}

fn graphs() -> impl Strategy<Value = (FileLinks, Vec<FileLink>)> {
    (1usize..40)
        .prop_flat_map(|files| {
            let link = (0..files, 0..files, 0.01f64..5.0).prop_map(|(from, to, weight)| FileLink {
                from,
                to,
                weight,
            });
            (Just(files), prop::collection::vec(link, 0..120))
        })
        .prop_flat_map(|(files, links)| {
            let shuffled = Just(links.clone()).prop_shuffle();
            let graph = FileLinks {
                files: (0..files).map(|n| format!("f{n:02}").into()).collect(),
                links,
            };
            (Just(graph), shuffled)
        })
}

proptest! {
    #[test]
    fn every_file_is_in_one_group_whatever_the_order_of_links((graph, shuffled) in graphs()) {
        let detector = Louvain::default();
        let groups = detector.detect(&graph);
        let mut members: Vec<usize> = groups.concat();
        members.sort_unstable();
        prop_assert_eq!(members, (0..graph.files.len()).collect::<Vec<_>>());

        let reordered = FileLinks { files: graph.files.clone(), links: shuffled };
        prop_assert_eq!(detector.detect(&reordered), groups);
    }
}
